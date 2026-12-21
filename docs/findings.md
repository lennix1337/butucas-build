# VIctory performance findings

Measurements from 23-27 November 2026 are in [archived findings](findings-2026-11-23-27.md).

See the [12 December upstream review](upstream-review-2026-12-12.md) and [v11 native-frame trials](findings-v11-2026-12-12.md). The integral gate remains unmet.

## What holds the card's memory, and the line held lower (RTX 4070 SUPER, 2026-11-27)

From the diagnostics runs memmap2 (9.4 GB in use of 10.9 GB budget) and memon8, and the RT release run `rt-rel`:

| Holder | MB | Note |
|---|---|---|
| Blocks of host textures the title fills | 6,656 (5,150 held) | the queue fills to 90 % of the budget, 29,000 title textures (12 GB) still wait; 12,756 of 12,916 copies are shown by a descriptor slot, so the sweep cannot let them go |
| Holes in those blocks | ~1,500 (1,376 in free ranges; 230 in ranges under 1 MiB, the largest 28 MiB) | only moving slot-shown textures empties a block (not done) |
| Copies of title buffers on the card | 704 (646 held) | `VICTORY_CARD_BUFFERS_MB=1024` |
| Host render targets (DLSS in) | ~1,050 | 660 alive |
| Rest (DLSS, swap chain, descriptors, driver) | ~1,000 | |
| BVH arena (RT only) | ~830 | 13 chunks of 64 MiB, 13,000 pages held: it is not oversized, the 1,984 MiB is address space only, chunks are made as pages come |

The 6 GB/s the card reads from the PC while RT is off (rxpci 7.3 GB/s in `membase`, 6.0 in `rt-rel`) is
not paging: it is the card reading the copies of the title's windows outside buffers (vertex, index and constant
memory the CPU writes, 4,300 windows, ~2 GB, in PC memory the card maps: "PC memory mapped" 5.6-6.3 GB with the
upload and shared buffers). `VICTORY_PORT_POOL=1` (windows in place, off, not run) and `VICTORY_WINDOWS_BAR_MB` aim at them.
So the RT frame (55.7 ms with 4.2 ms of RT on the card, sm 99 % in both) is bound by the same work as the rest, not by VRAM paging.

Changes:
- `Play-VIctory.cmd`: `VICTORY_CARD_BUDGET_MB=6800` (existing switch). The texture line, the sweep and the
  reserves follow the budget, so the process holds near 8 GB and the RT arena is counted inside it.
  Costs resident textures (the queue already left thousands waiting).
- `VICTORY_TEXTURE_MAX_DIM=<texels>` (tiles.rs, off): levels over it are not held by textures made level by level
  (no tiles, no upload, views start below). Opt-in; not run. Only textures the title leaves partly mapped or viewed from
  level 0 are made that way, with `VICTORY_LEVELS_ON_DEMAND=1`.

Measured (`quick` build, `RELEASE=1`, 60 s; the earlier numbers are release builds, so frame times do not compare):

| Run | Switches | p50 / p95 / p99 ms | VRAM | PC memory mapped | RAM (private) / commit |
|---|---|---|---|---|---|
| vram-rtoff | launcher defaults, budget 6800 | 35.3 / 55.4 / 64.5 | 7.5 GB (was 9.0-10.4) | 5.4 GB | 17.4 (10.7) / 20.0 GB |
| vram-rton | five BVH switches, MIN_FPS=1; **a build ran during the measure** | 48.4 / 120.7 / 227.2 | 8.6 GB (was 11.0) | 5.6 GB | 18.9 (12.0) / 23.0 GB |

Slot-shown copies and idleness (2026-11-27, read from the code, not run): a shader picks textures from the
heap by a computed index and nothing on the CPU sees that read; `used` of a copy is stamped only by the pass
over written slots and by table reads. So "idle" is not known for a copy a title slot shows, and the sweep
must not null its slot (a texture in view would go blank). What is safe: dynamic slots (up to 2^20 in a ring)
are made by the list that takes them and given back after its submission, but kept the host texture until
reused, so the census counts them as "shown by a descriptor slot". `VICTORY_SWEEP_SLOT_SHOWN=1` lets the
sweep drop those (a slot seen free with the same texture twice, a ring's round apart; descriptor made null,
host texture retired behind the submissions). Not run; the memory line says how many it let go.

RT on stays 2.5 GB under the 11.2 GB budget. The frame figures of both runs are not a verdict (quick build, the RT run
polluted); the RT-off p50 against 32 ms of release runs needs a release A/B.

## The held budget turned buffer copies down; the arena's room is kept instead (RTX 4070 SUPER, 2026-11-27)

The launcher's `VICTORY_CARD_BUDGET_MB=6800` above is gone again. With ray tracing on the card still had 9.1 GB in use
against it, so `shadow::card_room_for` refused every card copy of a title buffer asked for after the world's first frame
(704 turned down, 200 MB), and the compute passes that read those buffers read PC memory over the bus.

| Run | Budget | Card's frame | One of the builder's dispatches | Buffer copies turned down |
|---|---|---|---|---|
| rt-p4 (13:53) | 10,931 MB (system) | 28.4 ms | 0.15 ms | 0 |
| out-base (15:28) | 6,800 MB (held) | 71.7 ms | 22-42 ms | 704 |
| st2-load | system | 41-43 ms frame in the window scene | 0.15 ms | 0 |

Without the held budget and with nothing else the card stood at 11.0 GB of 11.1 (st1-fill, 3 fps while pipelines were
also being made): the texture queue fills to its line and the by-address arena then takes 0.8 to 1.3 GB with no room
test. `VICTORY_CARD_ROOM_FOR_ARENA=1` (launcher default; `memory::arena_room_kept`) has the queue and the sweep count
the arena's chunks not made yet as used. Run auto1-1127-1650 with it: 9.9 GB in use of a budget of 11.1, no buffer copy
turned down, 320 MB still kept for the arena and 1,995 MB for targets at the end. Its frame time (p50 65.9 ms) is no
verdict: 600 pipelines were still being made through the measure, quick build.

`VICTORY_PIPELINE_SAMPLER_TABLE=1` is a launcher default too: st2-load loaded 2,263 pipelines from the library and made
246, where runs without it made 1,000 to 1,600 every time (those with static samplers are not stored); no draw was
refused for its sampler table.

## Frame generation on, no pipeline made outside the library, and settles outside the lock measured (RTX 4070 SUPER, 2026-11-27)

Quick diagnostics builds, ray tracing on, the open world, launcher defaults plus what each row names.

| Run | What | Result |
|---|---|---|
| fg1-1127-1703 | `VICTORY_FRAME_GEN=1`, sampler tail 512, `VICTORY_SAMPLER_SUBRUN=1` | 42.8 frames shown for 21.5 rendered; 91 stages left static, 90 pipelines made outside the library (tail 256: 338 and 325) |
| fg2-1127-1710 | + `VICTORY_FRAME_GEN_UI=1`, tail 1024 | the planes' size warning gone, 2.00 shown per rendered; 644 slots used, 0 static, 0 made outside the library |
| lock1-1127-1716 | `VICTORY_AB=20,VICTORY_SETTLE_UNLOCKED` | off 52.3 / 51.5 ms median, on 51.9 / 51.1: noise |

`VICTORY_SETTLE_UNLOCKED` stays off: the new line says only submissions hold the submission lock (16 a frame, 33.7 ms),
settles 0.0 ms, and the submitting thread never stands with an empty line. Its 50 ms frame is its own work (18 ms user,
8.6 ms kernel in submissions), not a wait for someone else's lock; the card is not the limit either.

## Windows left in the PC's memory, and `VICTORY_WINDOWS_ROOM` (RTX 4070 SUPER, 2026-11-27, read from logs and code, not run)

Where the card reads the PC's memory with ray tracing off (runs gpu1, gpu2, vram1 of 2026-11-27; 20.8 / 20.3 / 21.4 fps,
rxpci 4.0 / 4.0 / 5.2 GB/s, sm 91-97 % at 75-85 W): the copies' own traffic is 36 MB a frame up and 40 MB fetched, so
about 165 MB a frame of rxpci is shaders reading PC memory. The heaps that shaders read in the PC's memory:

| Memory | Size | Read by shaders | Bus a frame (estimate) | Source |
|---|---|---|---|---|
| Windows outside buffers with no card side | 2,034 MB alive in 4,382 windows; 0.7-0.9 GB of them without a card side | vertex, index, constants of the title's allocator | most of the 165 MB | copystat memory line: host copies 2,571-2,604 MB alive, 1,703-1,941 MB with a card side |
| Title buffers over the cap or turned down | 0.1-0.3 GB | compute passes | tens of MB | same line, `no card copy` lines (none logged in these runs) |
| Upload buffers (list scratch, sends) | 123 MB scratch, 47 chunks spare | copy engine, a few root constants | small | memory, what holds it |
| By-address arena (ray tracing) | 0.8-1.3 GB | rays | on the card unless `VICTORY_MEMORY_CARD_MB` or the room refuses it | `memory.rs`, `shadow::by_address` |
| CPU sides of card copies, readback, shared scratch | 2-3 GB | the CPU, not shaders | none | |

`VICTORY_CARD_WINDOWS_MB=2048` alone (gpu2) changed nothing: card copies went 1,703 to 1,941 MB, rxpci 3,964 to 4,010,
because a window is refused once the card is past 80 % of its budget (9.4 GB of 11.0 there), and with ray tracing on the
arena's chunks (830 MB and up) are counted against the same cap. `VICTORY_WINDOWS_ROOM=1` (off, read once, `shadow.rs`):
only title windows count against the cap, the line is 97 % as for buffers, the texture queue keeps up to 1,024 MB for
windows not made yet (`shadow::window_room_kept`), and the cap defaults to 18 % of the budget, at most 2,048 MB. Costs up
to the same bytes of texture room. Not run: it needs an A/B against rxpci and the frame.

## Write-behind pump (`VICTORY_DIRTY_PUMP=1`, `VICTORY_DIRTY_CHECK=1`; off by default; built, not run in the game)

Not the refresh memo: the front refresh is not changed and asks nothing new. What moves is the copying. Dirty events
(`dirty.rs`) are an epoch per 64 KiB cell, bumped where a block goes from clean-by-bits to maybe-written (`unpublish`,
which every clearing of the `PUBLISHED` bit goes through, `wrote`, `landing`, `landed_beside`, the end of
`kernel_writing`, every change of mapping). One thread (`victory-dirty-pump`, below normal, normal for the length of a
copy) calls the existing `Shadow::update` on the last refreshed span of every window copy that no shader was ever
declared to write, once its cells have had no event for `rest()` + 0.5 ms, and certifies the span if the guards then know
it clean. The sampled check (1 in 64 certified spans copied anyway) stops the pump for good when it finds bytes to copy
with no event since. Dekker flag `Shadow::pumping` keeps the pump's copy from running beside a first shader-write
declaration (`Shadow::writing`). The test for it is `watch::dirty_tests` (a store between protect and copy, a resting
block, every source of an event) and `dirty::tests`.

Expected, from `submit-thread-design.md` (derived, not measured): 3-4 ms of the 7 ms the submitting thread waits in a
front flush, if the pump takes 70 % of the refreshes that copy. Bar for keeping it on: 3 ms median in a paired in-run A/B
(`VICTORY_AB=2,VICTORY_DIRTY_PUMP`, `VICTORY_FRAME_INTERVAL_US=8333`), no `missing events` in the pump's line, and no rise
in the port-6 fault count that costs more than it saves. Note the title's threads pay a fault and a `VirtualProtect` for

Review fixes (same switch): a span the pump cannot certify (foreign, absent, aliased or open blocks) is copied again
only for an event newer than the one read at the end of the last such copy, or after 64 quiet times, and the wait
between copies doubles (the pump's own failed covers raise events, read in at the end of its copy). A certified span the
title writes again within 50 ms of its certificate twice in a row is left to the front refresh for 250 ms; the pump's
line counts those second faults ("written again soon after"), the hot and stalled visits, and the events of title
memory. A shader-write declaration by any path (`Shadow::writing`, the picked views too) sets `declared` before waiting
for `pumping`; `pumping` is cleared by a drop guard; the pump's copy runs its `wide` jobs on its own thread (never in
the shared queue); the pump takes normal priority for every lock it holds (the copies' list, `memo`, `pending`).
every block the pump guards that the title then writes again.

## Submission groups prepared beside each other (`VICTORY_PREP_WORKERS`, `VICTORY_PREP_MODEL`)

Status: step 0 and the pieces under the concurrent part are in; the dispatcher that prepares a group on another thread is
not. Nothing here is measured yet. Design: submit-thread-design.md, "submit groups concurrently with per-group commit
tickets". Code: `host/prep.rs` (model, tickets), `shadow::Prep` (the number and snapshots of one preparing, in place of
two process globals for a thread that has one), `watch::alongside` (askings with numbers of their own beside each other).

`VICTORY_PREP_MODEL=1` (or any `VICTORY_PREP_WORKERS` above 1; A/B-able): per group the thread times seven sections of
`Host::submit` (head: lock, card-step plan, waits for flights; asking; stale pass; refreshes ahead of the steps; the steps,
fills and last refreshes; snapshots and picked declares; sync list and send) and judges the group against the one before it
by the design's static admission test (another queue, a wait not met at the join, steps that write title memory in either,
reads of what the one before writes, refreshes still to come). The frame line "model: X -> Y ms" replays the measured
sections with 2 and 3 workers in the order `submit` runs them: the head first, in group order (after the group before was
sent when the group is not admitted), then the asking and the refreshes ahead of the steps as the only sections that overlap
groups before, then the stale pass (T-C), the steps and declares as one serial chain (T-B holds the whole walk of the steps),
then the send (T-D); a worker takes a group when the one k before has been sent. The design stops if Y is above 25 ms.
Read it with the "prep model" lines beside it.

`VICTORY_PREP_WORKERS=2`: the groups still go one at a time, but each takes its tickets in order, with its own `Prep` and
its asking standing beside others' (the per-range numbers). The result must be the serial run's: A/B against 1 should be
neutral; a difference is a bug in those pieces, not a gain.
The group's number is taken with the submission lock held (submit is called from title threads, the lane and the present
thread: a number taken before the lock would not be lock order, and a later group could wait at a gate for an earlier one that
waits for the lock). With the dispatcher the numbers must be issued by the one thread that dispatches, in the order it takes groups.

Not written, in the order it is needed: (1) virtual declares, `Shadow::update_around(extra_busy)`: a later group's refresh
of a host copy must skip the ranges an earlier group's shaders are about to declare (their declare is at T-B, after);
(2) the plan of card steps (T-A) reads the flights of the group before, so it comes after that group's send, and `run_deferred`
declares ranges while it walks steps (T-B is the whole walk until those are lifted out of it); (3) the flight goes into
the line in `send_late` after `submit` returns: T-D must cover it; (4) the dispatcher in `queue/behind.rs` with k
worker threads, spin-then-park hand-over (`Tickets` has the gates) and `wide_threads() / k` of the pool for each.

## VICTORY_ASYNC_COMPUTE: the title's compute queues on a real compute queue (+0.6 ms, off)

Off by default, read once, live-toggleable; needs the late wait and is a no-op with `VICTORY_THIN=1`. Code and switch doc: `crates/victory-gpu/src/host/async_compute.rs`.

The title's compute queues have so far been run on the one direct queue. With the switch, a title list recorded for a compute queue is recorded as a D3D12 COMPUTE list (the list type must equal the queue type; `examples/list_type_probe.rs` shows both mismatches remove the device) and executes on a compute host queue, with fences between the queues for every hazard the layer makes: textures, the card's hash chain, our steps, tile mappings, memory values. A copy queue retires flights so `host.fence` stays monotone. Moves of textures out of drawing states go to a direct handoff list; compute lists use compute states only. Lists the compute queue cannot take (depth plane twin pass) fall back to direct, sticky.

Why it differs from `VICTORY_UP_QUEUE` (0.00 ms): that moved uploads to a copy queue, which only added a hop for bytes the card already waited on. This moves work the card executes (compute), so it can overlap with the direct queue's drawing; the stats line "async compute per frame" shows title compute calls and their share, waits by reason, handoffs.

Measured on 29/11 (ac2, 37 pairs, works with `VICTORY_THIN=1` since): +0.62 +-0.19 ms p50, submit thread +0.43. The title sends 21 compute submissions (38 lists) a frame, only 11 of them with no wait of their own; our steps on the card add 25 to 30 waits between the queues, and following what the queues share turns `VICTORY_RECORD_BEHIND` off (submit thread 25 ms against 20). To be worth it, the steps of a compute submission would have to be recorded on the compute queue too. A compute list must not be given `PIXEL_SHADER_RESOURCE` as a state (the first run closed lists as invalid by that). Not done: title fences are not mirrored on the GPU; DLSS in compute lists stays with the title's FSR.

## `VICTORY_SHADER_HOT`: fewer barriers and handle loads in the translated programs (2026-11-27, not run on a card)

A census of the translated programs (the translate command, host waves of 32, every program through `dxil.dll`) showed
where a heavy compute program spends its instructions: group barriers around the exchanges of the two host waves of a
console wave64 program, and descriptor heap handles made again in many blocks. `VICTORY_SHADER_HOT` (off, read once,
`emit/mod.rs`; bits 2 fused first-lane exchange, 4 exchange slots taken in turn, 8 handle hoisting, 16 barriers between
LDS stores of constants; `1` is all) cuts them. It is a translation switch (the shader cache keys on it), so a run
compares it with another run, not with `VICTORY_AB`. Measured: statically, 5,361 group barriers in the translated
programs fall to 3,414 (2,849 programs, every variant validated, the same three mesh programs refused as before); with
the switch unset the DXIL is byte for byte what it was. Run on the hardware device: the chained first-lane reads give
the console's values in every form (`chained_first_lane_reads_give_the_consoles_value_under_every_hot_cut`). Not
measured: the milliseconds on the card. Not done: scalarising SGPR-derived values (the host has no scalar unit to
give; the uniform values already come from root constants and are not recomputed per lane).

## `VICTORY_HEAP_KEEP_FREE`: descriptor-slot resources held without a mutex per slot (not run in the game)

Profile prof2-1128 (ETW, 15 s in the world) put 6.4 % of the list threads' samples in locking the per-slot mutex of the
descriptor heap's kept resources, 1.5 % waiting and 1.1 % unlocking. With the switch on (read when a heap is made, so it
cannot flip live) a slot is one atomic pointer: the same resource again is a load, a change is one swap. The recording
path's "does the slot hold something" check (`kept_present`) is a plain load and takes no lock; the heap-wide pin mutex is
for the free-slot sweep and diagnostics only. Known cost: while the sweep has a slot pinned, a writer to that same slot
misses its fast path and the pinner retires its reference on put-back (once per freed slot per sweep). Estimated saving:
the 9 % of list-thread samples above, less the retire pushes; not measured. To measure: `VICTORY_AB=2,VICTORY_HEAP_KEEP_FREE`
cannot flip it live, so compare two runs' stats lines (sweep microseconds, retirements).

## Deciding "nothing changed" cheaper (`VICTORY_CLEAN_FAST`, 2026-11-29; A/B measured, default still off)

Profile of a 15 s walk in the world (prof2-1128-0019, 96 s of CPU on all threads): `known_new`
1.3 % of all samples, `watch::nothing_new` 0.8 %, btree walks of the journal's notes the most
of the rest, `kernel_written` (`GetWriteWatch`) 0.5 %, `stale_of` 0.6 %. The kernel asking is
the question itself and stays. `VICTORY_CLEAN_FAST=1` (off by default, flips in a run with
`VICTORY_AB=<s>,VICTORY_CLEAN_FAST`): a flush's spans are told from each copy's last answer
(the memo of `VICTORY_REFRESH_MEMO`, whose threads' questions fell from 9 to 0.5 ms a frame)
in runs of 32 under one look at the journal on the threads, and in a small flush on the
submitting thread under one look for all its spans, without asking the memo of a large
flush's spans on the submitting thread first (what made the memo cost it 1.9 ms). The memo's
look at "was a page noted since" reads one load per 256 KiB (`RECENT_GROUPS`) in place of one
per 4 KiB, for spans up to 4 GiB in place of 256 MiB.

Two `quick-diag` 60-Hz/no-frame-generation captures alternated the switch every 2 s
within each run, in the same process. `scripts/capture/abfx.py --bracketed` takes an
ON phase minus the average of its immediately preceding and following OFF phases,
after rejecting phases with fewer than 5 frames or more than 10% difference in draws.
In `ab-clean-fast-1129-0939`, 52 comparable triples gave a median **-0.72 ms**
in p50 (35/52 better), p90 **-1.75 ms**, p95 **-1.63 ms** and p99 **-1.88 ms**.
In `ab-clean-fast-repeat-1129-0949`, 54 triples gave **-0.62 ms** (40/54
better), p90 **-1.88 ms**, p95 **-2.70 ms** and p99 **-6.05 ms**. The fixed
capture windows contained only 29 and 30 qualifying triples, respectively.
These are *medians of paired phase-percentile differences*, not the run's p95/p99
or a proof of uninterrupted smoothness. Whole-run p50/p95/p99 was
35.7/58.3/87.7 ms and 34.5/66.5/124.7 ms, with 6 and 11 world freezes.
The two runs had different median draws (6323 versus 4626), and the second
included an allocation-free `shown_already` change in `xmem.rs`. They confirm
the sign of the *in-run* effect but cannot be compared as separate baselines.
The ~0.6-0.7 ms p50 gain is below the 1 ms integration bar; the switch stays
off by default. Causes of world freezes remain in kernel address-space
mapping and landing/write-watch contention. Do not describe the switch as a
60-FPS or freeze fix.

## Claim waits parked instead of yielded (2026-11-28, not measured in a run)

`VICTORY_CLAIM_PARK=1` (off by default, A/B-able in diagnostics builds): a thread that does not get a
block's claim after 64 spins (`watch::bits::Claims::wait_for`) waits on the claim's word
(`WaitOnAddress`, 2 ms cap) and the holder wakes it when the claim is let go, instead of
`SwitchToThread` in a loop. Profile prof2-1128-0019: that loop is `ZwDelayExecution` under
`Claims::wait_for`, 1.0 % of the title threads' samples (~0.29 s CPU over 15 s) and 1.8 % of
`victory-heap-sync`'s; those samples go away, and the waiter no longer takes a core while the holder
(often itself ready, waiting for a core) runs. Not yet run in the game: whether the wake latency costs
the title's fault more than the spin saved is for an in-run A/B (`VICTORY_AB=2,VICTORY_CLAIM_PARK`;
the port-6 line counts the parks). Not done: bigger unguard granularity for blocks that fault every
frame (`VICTORY_GUARD_HOT` already rests them longer) and batching re-protection off the title's thread.

## Smooth Motion (driver frame generation), `victory smooth-motion on|off|status`

Sets NVIDIA's own frame generation for `victory.exe` in the driver's per-application settings, through NVAPI.
No `VICTORY_*` switch: nothing in this process changes, and the launcher and `play` never call it. The settings
stay in the driver until `off`, and the profile goes by file name, so the copy `capture.sh` runs at
`runner\victory.exe` gets the generated frames too. Run `victory smooth-motion status` before a measurement
(60 fps, no frame generation) and `off` if it says on. Compiled and unit-tested only; never run against a
driver, and the delete call id is the least checked. `off` deletes the exe's two settings, so a global Smooth
Motion setting in the driver's base profile would still apply.

## Freeze classes across four recent runs (2026-11-27, freezes)

84 "freeze over" lines in `v2-1127-2257`, `ab-spread-1127-2307`, `ab-ask-1127-2311`, `dt-fix60-1127-2245`
(count of freezes naming the phase / ms summed in the 50 ms looks): `streaming: a request` 224 /
75 s (dstorage workers, background, not what the frame waits on); the present waiting for the one
before 32 / 24.7 s (the consequence); the title's `CopyPageMappings` 45 / 17.0 s and
`XMemMapPhysicalPages` 30 / 7.4 s (streaming threads: the address-space lock and the remapping
lock, not CPU); `new memory: MakeResident` 46 / 11.1 s (list, submit, view threads); heap views
9.4 + 13.4 + 7.6 s (first pass, see above); landing read-backs 4.4 s.
`MakeResident` counted 111,000 calls and 37.7 s in 4.5 minutes (`ab-spread`), 125,000 from list
uploads (`HostList::upload`: the zeros of a new texture's levels and the source of buffer to
texture copies, one committed buffer made, made resident and mapped for each). Added
`VICTORY_UPLOAD_POOL=1` (off): those buffers are kept in power-of-two classes (64 KiB to 16 MiB,
256 MiB held) when their list is reset and given to the next ask; the stats line says how many came
from the pool. Not yet run in the game. The `CopyPageMappings` / `XMemMapPhysicalPages` cost is
the address-space lock behind the guards and the driver (see `VICTORY_MAP_LEAN` above); no change.

## New card memory waited for, and the idle list pool (RTX 4070 SUPER, 2026-11-28)

Runs at 60 without frame generation, `QUICK=1 AT=150 MEASURE=300 VICTORY_STALL_LOG=1`, diagnostics builds.

- Every buffer we make is made not resident, then made resident and waited for until mapped (`host.rs` `resident`, `mapped`). In upbase-1128-0432 that was 214,000 waits and 60.5 s in a 7 minute run, the longest 636 ms. The diagnostics counter "new memory waited for, by where it was asked for" names the places: about 180,000 came from the buffers each host list makes for itself (the indirect budget in shared and in card memory, the batch buffers), and the list uploads were only about 38,000.
- The lists were made again because the idle pool was full. `limited_host_ram` (32 GB or less, this PC) held it at 128, and a frame's burst of lists given back went past it: 43,405 let go in the run, each made again with new buffers. `VICTORY_IDLE_LISTS_WIDE=1` keeps 512 outside critical commit (the bytes cap is unchanged; a list let go gives the driver's memory nothing back). wide1b-1128-0522: 78 let go, mapped-memory waits 27.1 s to 9.4 s, p50 31.4 to 30.3 ms, p95 39.9 to 40.2, p99 51.2 to 49.1, max 83 to 77. In-run A/B idlewide-1128-0500: median -0.30 ms over 134 pairs (82 better), p90 -0.05 (the off phases trim the pool back, so the A/B shows only part of it). On by default in the launchers.
- `VICTORY_UPLOAD_POOL=1`, also with the shared write-back buffers of `CARD_STEPS=2` pooled (up1-1128-0440, up1skip-1128-0448), took 100 of 20,000 list uploads from the pool and did not move MakeResident a second (558 to 585): when a list's deferred work was dropped, its card steps' fills still named the buffer, so it counted two references and was freed. With the steps let go first, pool2-1128-0606 took 19,976 of 20,000 from the pool and the waits for mapped memory went from 9.7 to 1.0 s (p50 30.3 to 29.8 ms, p99 48.6 to 48.2 against spare1-1128-0554). On by default.
- The spare 4 MiB scratch chunks were held at 128 MB on the same PCs (`SPARE_MOST`, 1 GiB elsewhere): 88,500 made in 7 minutes, about 840 MB of new upload memory a second, each made resident and waited for. `VICTORY_SPARE_CHUNKS_WIDE=1` keeps 512 MB: abspare-1128-0545 median -1.70 ms over 121 pairs (110 better), p90 -4.30; spare1-1128-0554 against wide1b-1128-0522 waits for new memory 135,000 (37.8 s) to 46,000 (15.3 s), max frame 77 to 64 ms, slow copies 105 to 59. On by default. What is left of the waits: about 12,700 unordered-access buffers, and 65,000 read-back buffers made one per copy back (`texback.rs`, `list.rs` `read_back_buffer`).
- `VICTORY_COPY_SKIP=1` cut the time spent recording format-changing copies (twin and alias) from 23-29 ms to 3.4-9 ms a frame, but two of three runs with it had one 450-550 ms freeze in the window that runs without it did not have (skip1-1128-0325, skip1c-1128-0347). Off until that freeze is explained.
- `VICTORY_PIECES_PHSO=1` (depth bias, alpha to coverage and constant blend factors read from pipeline pieces, layouts checked against the console's own offline pipeline serializer): the depth-bias refusals went from 4 to 0 and nothing else moved (phso1-1128-0530: dropped draws 236 a frame in both, same picture of the lit cell). The depth-bias scale per depth format is a guess, so it stays off.
- Slot 0x218 of the device is the console's "make a compute pipeline from pieces". It is implemented; the launchers refuse it with `VICTORY_PIPELINE_PIECES_ONLY=graphics` because it once gave a grey world.

## Compute pieces against the console's serializer (2026-11-28, translator only, not run in the game)

Question: why did compute pipelines made from pieces (`VICTORY_PIPELINE_PIECES=1`, device method 0x218) give a grey
world, so that the launchers set `VICTORY_PIPELINE_PIECES_ONLY=graphics` and the title goes without them. The calls are
not a handful: 2,048 to 4,095 per run (graphics, 0x1c8: about 25,000).

What was checked. Compute shaders of our own (47 of them: 20 older ones of the compiler corpus and 27 built for this, over
`numthreads` from 1x1x1 to 1024x1x1 and 1x1x64, group-shared memory of 4, 16 and 32 KiB, root constants first and last,
root descriptors, tables, a static sampler, 3D and array views, wave intrinsics, a counter, descriptors and samplers
loaded from the heaps) were built with the console's offline compiler and put through its pipeline serializer
(run outside the tree, on a null GPU), which writes the four pieces of method 0x218.
Each result was compared with the container it came from: our reader of the pieces (`native::pieces::compute`) against
the container's own native program, field by field, and then both through `emit::translate`.
The files and scripts live outside the tree.

Confirmed, no mismatch: the packet layout of `compute()` (sides at +0x0c, flags at +0x12, RSRC1 at +0x14, RSRC2 at +0x18;
the compiler's own report names words 0 to 4 PM4 header, version and signature, program address (zero), thread x and y,
thread z and wave32, so the flag is bit 4 of the u16 at +0x12; 24 of the 29 `ACCC` compute containers of the title's book
have it set, the serializer's pieces from our shaders never did, because the compiler cannot be asked for wave32 here);
user SGPRs (bits 1-5), the group id SGPRs (7-9), thread id components (11-12), LDS in 512-byte granules (15-23, 4, 16 and
32 KiB came back exactly), VGPRs in granules of 4. The metadata (tag 0x403, records from +0x18, the 0x43 record's hash)
reads as the container's records; the program key (`program_of_pieces`) equals the container's `HASH` digest in all 47,
so the hash lists and the book match a compute pipeline from pieces by its program. In 42 of 47 the translation from
pieces is byte for byte the container's (the other 5 are refused the same way by both: `image_sample_c`,
`image_gather4_c_lz`, `image_get_lod`, an address loaded from memory, scratch). Differences that change nothing in the
translation: the VGPR count (granules, 8 against 5), 40 bytes of trailer after the code (a dword 0x8001 and zeros), and a
layout of one entry for a table parameter where the container has one a range.

The mismatch. Heap pointers. The container's layout has a `ResourceHeap` entry for a program that loads descriptors by
index (`ResourceDescriptorHeap[i]`) and a `SamplerHeap` entry for one that loads samplers (`SamplerDescriptorHeap[i]`);
the pieces' records name neither. 1,649 of the 2,763 compute programs of the title's containers in the book of earlier
runs have the first, 1,173 the second. Both are the last user SGPRs in all 2,763 (sampler heap the last; resource heap
the one before it, or the last without a sampler heap), and in the pieces from our shaders with either or both. The
records do mark the loads: a 0x42 record with byte 8 = 2 (1 for a view bound through a table or a root parameter), byte 9
the class (0 SRV, 1 UAV, 2 CBV, 3 sampler), byte 10 the resource kind, bytes 4-7 the code offset. What the reader did with
that, per shader (b1, b5, b6, b7, b9 of the set above):
- no `ResourceHeap` entry: the heap's base is unknown to the translation, which is refused ("an address with two computed
  terms"); a sampler heap in a compute program was refused outright. So a bindless compute program from pieces never
  translates, and a pipeline of it is refused at creation (`VICTORY_PIPELINE_PIECES_REFUSE_UNTRANSLATED=1`) or handed out
  and dropped at its first dispatch. About 60 % of the title's compute programs are of this kind;
- a root constants parameter that comes last before the heap pointers was sized to the end of the user SGPRs
  (`size_constants`), so it took the pointer for a constant (5 dwords against 4, 3 against 2).

This is a candidate for the grey world and not a proof of it: with the bindless passes missing and the others running, a
frame has some of its compute passes and not their producers. Nothing here ran in the game.

The fix: `VICTORY_PIECES_COMPUTE_FIX=1` (off by default, read once through `asked_for!` in `victory-gpu` `pipeline/pieces.rs::compute_container`, so it joins `VICTORY_AB` in a
diagnostics build, and passed to `native::pieces::compute_with`). A compute program made with it carries a flag in its part's head (bit 1 of the byte at +5, so
the translation cache keeps the two apart), and its reader gives the heap pointers their entries from the 0x42 records:
sampler heap at the last user SGPR, resource heap before it, a root parameter that reaches into them refused. With the switch
on, the 47 shaders translate to the same DXIL as the containers (bindless ones included; user data, samplers and root
bindings equal); unit tests: `compute_packets_read_as_the_serializer_wrote_them`, `heap_pointers_are_the_last_user_sgprs`,
`heap_pointers_are_left_alone_without_the_fix`, `a_parameter_in_the_heap_pointers_user_sgprs_is_refused`. With the switch
off the part's bytes and the reader are as before.

The same for vertex and pixel programs: `VICTORY_PIECES_GRAPHICS_FIX=1` (off by default, read once per pipeline through `asked_for!` in `pipeline/pieces.rs::graphics_parts`, passed to `Graphics::vertex_with` and `pixel_with`). It sets the same flag in the part's head, and the reader gives the heap pointers the last user SGPRs (sampler heap the last, resource heap before it) after the checks that already keep the vertex program's s0-s2 free. Motivation: about 789 of 931 "does not translate" warnings in live-main-1128-1251 were "an address with two computed terms" (vertex 348, pixel 92) and "an address not from a root parameter" (pixel 341, vertex 8). Compiled, unit tests on constructed bytes (`graphics_heap_pointers_need_the_fix`, `graphics_fix_is_a_flag_of_the_part_alone`); not run in the game, and that a graphics stage keeps its resource heap pointer before the sampler heap's, as compute does, is carried over and not checked against a graphics container.

Not verified: that the title's own 0x218 pieces (which this machine's runs only dumped, never kept) have these records and
this order, or that compute from pieces is grey for this reason; the pieces of an `ACCC` payload (the serializer writes
the NewBE program even from a container with only the other compiler's, so no ACO pieces were obtained); wave32 compute
(never produced by the compiler here); scratch and `image_sample_c`-like programs, which both paths refuse; programs the
title builds that none of the 47 resembles (indirect arguments, raytracing). The next step is a run with
`VICTORY_PIPELINE_PIECES_ONLY` unset and `VICTORY_PIECES_COMPUTE_FIX=1` on one warm cache, in-run (`VICTORY_AB=2,VICTORY_PIECES_COMPUTE_FIX`, diagnostics build; it acts when a pipeline is made, so only pipelines made after a
flip differ, and a cold phase needs a warm cache first) against the same build with the fix off, with the screenshot judged on the interior and the log's refusal tally ("pipelines from pieces: calls
refused by reason") read first: compute refusals for "an address with two computed terms" should be gone.

## Locks of the list threads left out, and fewer list threads (RTX 4070 SUPER, 2026-11-28)

The profile of the player build (profnew) put about a third of the list threads' time in lock traffic: futex waits, `Mutex::lock` and `unlock`, and `Arc` counts. `VICTORY_HEAP_LOCK_LEAN` (branch `heap-lean`, not merged) gave each list thread its own memory of a texture's host copy and skipped the host-written set, the placed-texture table and the texture queue when nothing would change. In ablean-1128-0716 (in-run A/B, 60 fps without frame generation, 126 pairs) it left out 838,000 lock takes a frame and the frame moved +0.10 ms at the median (48 of 126 better, p90 +0.45 ms). The locks are taken often but are not where the frame waits. A hit still raises two reference counts on the same hot lines, so that part of the cost stayed. The patch is kept outside the tree (`heap-lock-lean-0ed9cd4.patch`).

`VICTORY_THIN_THREADS` at 8, 4 and 6 in separate runs at AT=150 (thin8-1128-0644, thin4-1128-0652, thin6-1128-0700): p50 30.5, 29.9 and 29.8 ms, p95 39.4, 44.0 and 38.7 ms. The differences are under the 1 ms bar for separate runs, and 4 threads made p95 worse. The default stays at 8.

## The console's core split, and short write-combined ranges sent back (RTX 4070 SUPER, 2026-11-28)

`VICTORY_CORE_SPLIT` gives the last physical core to victory-submit and victory-send (level 2 also to the relay and the late wait) and keeps the title and our other threads off it, the way the console keeps one core for the system. It is read at load, so it was run separately at AT=150, MEASURE=300: cs0-1128-0741 p50 30.0, p95 39.1, p99 48.5 ms; cs1-1128-0749 29.9, 42.2, 50.1 ms; cs2-1128-0757 30.2, 41.6, 49.2 ms. The median did not move and p95 got 2.5 to 3 ms worse. On this PC the frame is short of cores, not of a quiet one, and taking a core from the rest costs more than it saves the submitting thread.

`VICTORY_WC_NO_BACK_RANGE_KB` (a short declared range goes back to the title even inside a large copy) was flat in the A/B run 1128-0731: median 0.00 ms over 128 pairs, 63 better, p90 +0.25 ms. Both stay off.

## Read-back and hash buffers used again, and what the relay waits for (RTX 4070 SUPER, 2026-11-28)

Every copy back to the title made its own read-back buffer (`Host::read_back_buffer`, a committed resource made in the driver call on the recording or closing thread), about 65,000 a run. `VICTORY_READBACK_POOL` keeps them in the upload pool's size classes and hands one out again after its list was reset; a copy whose box does not cover the footprint exactly still gets a new, zeroed buffer, so the title never sees an older copy's bytes. Two in-run A/Bs at 60 fps without frame generation: abrback-1128-0812 (129 pairs) median -0.10 ms, p90 -0.30 ms, 73 better; abuav-1128-0835 (131 pairs) median -0.20 ms, p90 -0.10 ms, 80 better. 4.2 to 4.9 buffers a frame came from the pool and none were made. The gain is under the 1 ms bar but kept its sign in both runs, so the launchers turn it on. Slow twin and alias copies did not fall with it (35 against 37 over 2 ms in abrback), and the longest went from 6.8 to 3.6 ms.

`VICTORY_UAV_POOL` cuts the copies' hash buffers from the card buffer blocks. Once the world is loaded only 0.1 to 0.2 such buffers a frame are made; about 80 % of `uav_buffer`'s 13,500 waits happen while loading (indirect batch and hash buffers). In abuav it cut none in the window and read -0.10 ms (noise). It stays off.

The relay's long waits (25 of 68 long frames in stutter60e-1128-0154) are its own copy-queue fetch of the pieces shaders wrote, about 41 ms in those frames against 3.3 ms on average. At the same times victory-card-awake's tiny fence wait stood 402 ms, so the card or its scheduler stalls as a whole and the relay is one victim. Every relay wait is required: the title may read those bytes as soon as it sees the fence. The 8 freezes of abrback all fell in the first 25 s of the window, with the title's `CopyPageMappings` and `XMemMapPhysicalPages` and our synchronous `MakeResident` (up to 959 ms on victory-submit).

## Everything that gained 0.1 ms, tried again (RTX 4070 SUPER, 2026-11-28)

The owner asked for every switch that had shown a gain to be turned on. The five live ones were run together in abfast-1128-0950 (in-run A/B, 76 to 82 pairs each). Against abnight1-1128-0311 earlier in the night:

- `VICTORY_POOL_CRITICAL_KEEP`: median -0.15 ms, p90 -0.10 (abnight1 -0.10). Same sign twice: on in the launchers.
- `VICTORY_HOST_READ_WAIT`: median -0.10 ms, p90 -0.05 (abnight1 -0.10). Same sign twice: on.
- `VICTORY_TITLE_RECORD_PRIORITY`: +0.20 ms (abnight1 -0.40). The sign flipped: off.
- `VICTORY_CARD_GATHER`: 0.00 ms, p90 +0.70. Off.
- `VICTORY_UAV_POOL`: +0.15 ms (abuav -0.10). Off.

`VICTORY_THIN_THREADS` is read at load. With six list threads, thin6-1128-0700 measured 29.8/38.7 ms (p50/p95) and allon-1128-0956 (all five above on as well) 29.2/38.8 ms, against 30.5/39.4 (thin8-1128-0644) and 30.0/39.1 (cs0-1128-0741) with eight, all at AT=150. The launchers now use six. Each of these is under the 1 ms bar; they are on because the owner asked for every consistent gain.

A design panel (five approaches, three judges, plan outside the tree) found about 2.7 ms of credible cuts in total on the present architecture: the submit thread's structural pieces (refreshes about 8 ms, write-watch asking 4.4 to 5.4 ms) and about 15 to 17 ms of the title's own card time stay. 16.7 ms needs the CPU to stop checking and copying title memory every frame, which none of the designs reaches.

`VICTORY_LIST_SUMMARY` (what a list touches summed once at its close, host/summary.rs) was the first step of the design panel's plan and the largest median gain of the night: lsum60-1128-1004 -0.60 ms (35 of 45 pairs better) and lsum60b-1128-1010 -0.70 ms (46 of 59), with about 1,700 summaries used a frame and none made late on the submitting thread. p90 was worse in both (+0.10 and +0.60 ms). It is on in the launchers at the owner's request for every consistent median gain; the p90 cost is noted where it is set.

`descriptor::host::tests::views_off_their_elements_get_a_copy_of_their_bytes` failed once in the workspace gates while a game was starting on the same card, and passed three times alone. A card test run beside a game is not a result.

## Where the 60 fps frame waits: three probes in one run (probes-1128-1052)

A quick-diag build on integ-main, launcher defaults of 28/11 plus `VICTORY_GPU_TIMING_LISTS=1`, at 60 fps without frame generation: p50 31.0 ms. It ran `VICTORY_AB=2,VICTORY_PULL_BOUND,VICTORY_BURN,VICTORY_CARD_BURN_US` with 71 pairs.

- **CPU room (`VICTORY_BURN`, two spinning threads, 42.8 ms of CPU a frame):** median +1.40 ms, 55 of 71 pairs worse. That is about 0.7 ms per logical CPU taken away. CPU starvation is real but shallow. It is below the 1.5 ms per CPU the audit set before the descriptor redesigns are worth building.
- **Card room (`VICTORY_CARD_BURN_US`, a 3.2 ms dispatch on 0.68 of the frames, about 2.2 ms of card a frame):** median +0.80 ms, 49 of 71 worse, p90 +2.3. About a third of added card time reaches the frame, so the card is partly on the chain.
- **Per-list card time (`VICTORY_GPU_TIMING_LISTS`):**
  - the direct queue is busy 23.96 ms a frame, 72 % of the time, over 208 lists a frame;
  - the longest list takes 5.0 ms and holds the compute programs two of them, the latter the hottest program of the shader census.
  - This is the first card figure taken without splitting submissions, and it says the card alone is above 16.7 ms.
- **Refreshing bound runs (`VICTORY_PULL_BOUND`):** median -0.30 ms (noise). It left only 2.9 MB a frame as it was. The bytes are elsewhere: 28.7 to 32.0 MB a frame (4.9 to 6.1 ms) are taken into card copies that shaders write, which is the written-whole heap of the audit's first redesign.
- **Consequence:** 60 fps needs the card cut by about 30 % as well as the CPU chain. Card work (the shader census's 1-2.5 ms, our own passes) is no longer "only after the CPU".

## Declared writes bound by the title's protections (built, not run in the game)

`VICTORY_DECLARE_BOUND=1` (off by default, A/B-able in a diagnostics build) cuts the ranges
"under flights' shader writes" of a copy in the card's memory to the bytes whose allocation
the title let the GPU write (console bits 0x2000 and 0x10000; 0x8404 is read-only, 0x2404 is
written). The rest of the declared view, the title's constant rings in the same heap, is
refreshed as a copy no flight holds, under the CPU side's lock, and the landing skips it as
it skips anything noted to go up. The compare after a flight still covers the whole view and
is the miss detector: `declared writes (...)` in the frame line counts bytes it found
changed in a read-only class. The census (`VICTORY_DECLARE_CENSUS=1`, diagnostics builds)
counts pages under flights with a shader write landed in 600 frames (a), fill sources the
same (b), pieces fetched in granules not changed before (c), and by class and 64 KiB block of
the big heap the bytes sent up, fetched, constant buffer reads and blocks both sent and
fetched. Stop rule from the audit: (a) or (b) over 1 %, (c) at 1 piece a frame after
warm-up, or blocks shared by shader and CPU writes means the coupling is real. The bit
values are a reading, not a header: the miss counter is what tests it.

## Pipeline pieces: refusals taken by default (2026-11-28, compiled and unit tested, not run in the game)

Run base-b-1128-1344 (warm, main a56e617). The "calls=" figure of a pieces refusal is the index of the call that first logged it, not a count. Per reason:

- Cull distances in `PA_CL_VS_OUT_CNTL` (bits 8-15 beyond the clip bits, e.g. 0x1400f00 with `SPI_SHADER_POS_FORMAT` 0x44), `DB_SHADER_CONTROL` EXEC_ON_HIER_FAIL / EXEC_ON_NOOP and a MASK_EXPORT_ENABLE with no mask channel (Z format 0 to 2) are read by default. Source: public radv register writes (`amd-pm4.md` A1 to A3); the consumers are the vertex signature's `SV_CullDistance` rows and the pixel part's `DB_SHADER_CONTROL`, which translation reads only for DEPTH_BEFORE_SHADER and Z_EXPORT_ENABLE. Off with `VICTORY_PIECES_PUBLIC=0` (it was `=1` to turn them on). A real mask export (Z format 3, 7, 9) stays refused.
- Input element word 0 (semantic index, captured 0 and 1 on two elements of one name) and word 2 (slot, captured 1 to 8 with offset 0) are read by default, as D3D12's element description orders them. The index goes to the vertex signature rows and the host's `SemanticIndex`, the slot to the part's fetch records and the host's `InputSlot`. Words 4 and 5 (class, step rate) stay refused, as does a duplicate name and index. Off with `VICTORY_PIECES_ELEMENT_WORDS=0`. Risk: a title that draws a slot above 0 without binding it (the host binds what the title's own vertex buffer call gave).
- Not settled, still refused: `SPI_SHADER_COL_FORMAT` UNORM16_ABGR (5) and SNORM16_ABGR (6) (the lowering has no `v_cvt_pknorm_*`; the captured 6 goes with an R16_UNORM target where the public driver picks 5); `SPI_PS_INPUT_CNTL` FP16_INTERP_MODE (the register is clear, how the title packs the vertex side is not); a stage in the first extra slot (+0x68; the public sources do not name the stage and the translator has no hull, domain or geometry stage).
- Dual-source blending (`CB_BLEND_CONTROL` 0xe0010f01, One + Src1Color) decodes and maps (`VICTORY_PIECES_DUALSRC=1`), but the host keeping `SV_Target1` beside one bound target was never run in the game, so it stays a switch.
## VICTORY_WAIT_RESIDENT=0 (28/11, freeze-prof-1128; corrected 28/11)

Single runs of about 90 s with a 20 s window, with ETW on, no `AT`, no `VICTORY_AB`, and 2,200 to 32,900 pages/s of paging. Between runs of one configuration p99 moves from 54 to 69 ms, so differences inside that range are noise. The numbers are kept as measured; the conclusions drawn from them earlier were not proven.

- Baseline (WAIT_RESIDENT=1, then default): p99 57.2 ms, max 211.0 ms, 4 freezes (MakeResident 906 ms, VirtualProtect 53 ms, XMemMapPhysicalPages 101 ms).
- WAIT_RESIDENT=0 (freeze-nowait-1128-1128-1746): p99 54.2 ms, max 59.6 ms. Those figures hold only inside the 20 s window. The watchdog writes two lines per freeze ("frozen" and "freeze over"), so the earlier "2 freezes" was one freeze counted twice: **1 freeze, 1,109 ms, during loading** (at 37 s, world from 42 s), outside the window. Its longest phase is "a present waits for the one before it to be sent" (976 ms), which is the consequence of what sits under it, not a cause.
- The MakeResident freeze did not appear in this run. One run does not prove it is gone.
- The default stays 0 in Play-VIctory.cmd, play.rs SETTINGS and play-foxhound.ps1 until an in-run comparison shows otherwise.

## Combos tested over WAIT_RESIDENT=0 (28/11, freeze-prof-1128; corrected 28/11)

Same caveats as above: single runs, ETW on, no in-run A/B. "WAIT_RESIDENT=0 alone is the best" is not proven.

- Count "freeze over" lines only. Real counts: freeze-nowait 1 (load), freeze-async 5 (2 load, 3 world), freeze-nowaitpresent 7 (1 boot, 5 load, 1 world). The "11", "13", "15", "25" freezes quoted earlier were probably counted over both lines per freeze, or came from other scenes; they were not recounted and are not comparable.
- HEAPS_ON_CARD=1 (p99 69.1) and REFRESH_SPLIT=1 (p99 57.7) are already the launcher defaults, so these runs are the same configuration as the base. They show the noise between runs (p99 54 to 69 ms), not a regression.
- ASYNC_SUBMIT=1 does nothing with VICTORY_THIN=1 (code), so its p99 78.5 and its freezes are noise.
- JOIN_PARTS=0 (p99 43.5) ran another scene: 2,169 draws against about 6,000. Not comparable.
- A p50 of 37.0 ms as the base came from a 6,000 draw scene with PROFILE=1; the 30 ms runs had 4,400 to 4,930 draws and no ETW.
- SUBMIT_FRAMES=2 (p99 58.7), PORT_POOL=1 (p99 80.4), THIN=0 (p99 103.7), LIGHT_REFRESH=0 (p50 61.4) and DIRTY_PUMP=1 (p99 266.2) are single runs; none was repeated, so none is shown to be worse than the base.
- "The remaining freeze is architectural" was not shown. Each freeze names a different phase under the present wait: CopyPageMappings, the heap pass for textures, new card memory taken, landing read-backs and "landing: fetching pieces" with the host's Present for equal times (1,124 and 1,679 ms in the world). report.py now lists boot, load and world freezes with their three longest phases, and `BASE_DRAWS` marks another scene.

## Title's CopyPageMappings / XMemMapPhysicalPages against the landing (A2, 28/11)

Freeze logs freeze-nowaitpresent-1128-1128-2011 and freeze-async-1128-1128-1751: the title's mapping thread stands in "the title's CopyPageMappings" 150 to 707 ms, and `victory-relay` stands in "landing: read-backs, telling the title" for the same time. The mapping thread is "waiting for a push lock" (kernel wait reason 28, the process's address-space lock), never on one of ours; the relay is in no named kernel wait.

Lock chain: the mapping call holds `watch::MAPPING` for writing (`title_memory_remapping`) and `xmem::PHYSICAL` across its system calls (unmap, cut, map, commit). The relay's texture read-backs (`texback::land`, the ocean's height maps every frame) take `MAPPING` for reading, so they wait for the whole change; every fence signal the title waits for sits behind them in the line. The kernel lock itself has other holders (guards' protection changes, write-watch asking, DirectStorage); which one is not known until a log with the new phase names names it (xmem system calls, the views' lock, the mapping lock, the read-backs' tickets, each step of the landing).

New: always-on phase names for those waits; `VICTORY_REMAP_LAND_LATER=1` (texels of a read-back that meets a change of mapping are kept and tiled by the next landing, in order; off by default; not run in the game); `VICTORY_MAP_SAME=1` now skips identical remaps in `XMemMapPhysicalPages` and the page-mapping copies too (was `change` only; not run in the game, and how many calls are identical is not measured).

## Pipeline pieces: 16-bit half and the extra stage (2026-11-28, compiled, not run in the game)

- `VICTORY_PIECES_FP16_HALF=1` (load time, off by default) reads `SPI_PS_INPUT_CNTL` FP16_INTERP_MODE with ATTR0_VALID alone (captured 0x1080003, the radv `float16_shaded` value) as one 16-bit row of four low halves, no second row; ATTR1_VALID alone stays refused. Which half the title's vertex code leaves its channel in is not confirmed by an oracle, so the switch stays off until a run shows the parameter right.
- The 11,000 or so refusals "stage in the first extra slot (+0x68)" have no vertex stage: by elimination (D3D12 has no vertex-less graphics pipeline but the mesh one; the title has 666 mesh against 241 vertex programs; the packet's fixed block is 0x170 bytes, as the console's serializer gives for a pipeline with a geometry stage, against 0x11c for vertex and pixel) they are mesh programs. They are counted under their own reason. Still missing to make them: the thread-group size, vertex and primitive counts, topology, per-primitive outputs (the pieces' metadata has none of the stock container's mesh stage data) and the packet layout for this stage. The serializer's mesh entry point crashes offline (access violation in `PhSO_xs.exe`, no blob), so the layout cannot be had from it. The first 32 refusals, then one in 512, log the program's hash with the packet's words (`E-PIPE-PIECES-NOT-MADE-HOST`), to be set against the title's stock mesh containers of the same hash.

## Plan of 28/11: refuted or blocked (compiled branch, nothing run in the game)

- The 1.1 and 1.7 s Present freezes "in the world" (freeze-nowaitpresent-1128-1128-2011, freeze-async-1128-1128-1751) were the capture's own screenshot; `capture.sh` now takes it after the measure.
- `VICTORY_DECLARE_BOUND` has nothing to cut: the title never marks the read-only classes. Store extents depend on ring constants the CPU writes after the record; a recorded frame and `replay --slots` are needed.
- "An address not from a root parameter": all 2,087 stock vertex, pixel and mesh containers translate; the failures are of containers built from pieces.
- Two tests of `victory-shader` (`early_depth_is_given_where...`, `the_consoles_early_depth_test_is_declared...`) fail on main too, since af0568c8 counts EXEC_ON apart.
## FPS at dusk, 29/11 (RTX 4070 SUPER, the street save, 60 fps without frame generation)

How it was measured: `--features ab` builds (the player's build plus `VICTORY_AB`), phases of 1.2 s switched at random, many switches in one run (`scripts/capture/abmany.py` fits them together), the same save and place, 60 s of measure. One run gives a switch to about +-0.2 ms. The scene started the day at 31 to 34 ms p50 and is at 26.0 ms (38.5 fps, d5-1129-1625) with the launcher's defaults of this section. Builds of other agents ran beside most runs; they cost 1 to 3 ms, so levels of different runs are not compared, only pairs within one.

What gained, on in all launchers (p50 of pairs unless said; the number of runs in brackets):

| switch | gain |
|---|---|
| `VICTORY_COMPARE_HOT` (the compare of copies in card memory hashes what changes, the rest once a frame) | -2.7 ms (2) |
| `VICTORY_AWAKE_REST` (no keep-awake dispatches while the card works) | -1.4 ms (6) |
| `VICTORY_RECORD_BEHIND`, `VICTORY_SENDS_BEHIND` (the send thread records our lists) | -0.8 and -0.6 ms, submit thread -1.7 and -0.7 |
| `VICTORY_LIST_HOLDS`, `VICTORY_TABLE_ENTRY_ONCE`, `VICTORY_TABLE_NAMED` (list threads look things up once) | -0.6, -0.6, -0.4 ms; -16, -9, -7 ms of their CPU |
| `VICTORY_CLEAN_FAST`, `VICTORY_JOIN_FLAT`, `VICTORY_UNDER_SPREAD` (submit thread) | -0.6 ms; submit -0.5, -0.6, -0.6 |
| `VICTORY_BUFFER_COPY_FAST`, `VICTORY_LOOSE_READ_FIRST`, `VICTORY_LOCK_SHARDS` (window asks) | -0.3 ms; -2 to -3 ms CPU |
| `VICTORY_RETIRE_BATCH`, `VICTORY_CLAIM_PARK` | -0.2 ms each; CPU -7 and -4 ms |
| `VICTORY_INPLACE=0` (private title memory in windows over the bus's writes, not read in place each time) | 29.8 -> 28.1 ms, PCIe receive 7.0 -> 5.6 GB/s (c1, c2; separate runs) |
| `VICTORY_REFRESH_MEMO`, `VICTORY_OPEN_RUNS` (d2-d8, separate phases, noisy) | -0.8, -0.4 ms |
| `VICTORY_SCRATCH_BAR_MB=1024` | 3.1 GB less PC memory, no paging |
| `VICTORY_WATERFALL_FORMS` (a loop proven once stays proven in a program's other forms) | decal pass 148 -> 40 group barriers |

The bug behind half of the day's numbers: the pool of send memory was emptied by what was made ahead, so the submit thread made committed resources in the frame (11 % of it). Fixed in `send.rs` (6ed55325).

Flat or worse, off or removed: `WIDE_CREW` (a crew of kept threads: +0.10 +-0.47 ms, removed), `WIDE_ADAPT` (submit +1.2), `WIDE_LAZY_WAKE` (submit +1.0: waking late loses the parallelism), `SWEEP_SPREAD`, `ASK_RUNS_MERGED`, `MAPPING_SPIN`, `SPAN_LIGHT`, `SPANS_BORROW`, `LIST_MORE` (+9 ms CPU), `SUBMIT_HIGH`, mimalloc (28.3 against 28.6 ms, mi1 and mi0), `INPLACE_CARD`, `LT_VIEW_CACHE`, `LT_FIRST_USE_MEMO`, `LT_RETIRE_COARSE`, `TITLE_RECORD_WIDE` (+1.2), `EARLY_QUICK`, `HEAP_BUFFERS_MEMO`, `CARD_GATHER`, `STEPS_INDEX`, `LIST_HIGH`. `LT_NO_CENSUS` takes 3.2 ms of list CPU out of an `ab` build only, so a release build is faster than the numbers here.

What is wrong to do, learned here:

- `VICTORY_WAVE_WIDE_LAST=1` let programs run that nothing else translates (wave-wide branches, two group barriers each): 51 ms against 26 (d2 and d3 against d5), the card busy 90 % at 85 W with almost no memory traffic. Leaving only that program out (d4) did not give it back, so more than one program spins. Off; that program is in `VICTORY_LEAVE_OUT`.
- The 20 programs that ended in "no wave32 lowering" (translate list of 30/11) all stop at the same check, before the idiom of the local-waves form is looked at: the group is over 32 threads, it has LDS, and an LDS read and a write stand in one lane-branch region, where no group barrier can. `VICTORY_WAVE_WHY=1` now lists those regions (`WAVE64-LDS`). Only the wave-wide form (`widen`) translates them, and with `VICTORY_WAVE_WIDE_LAST=groups` all 20 translate, validate and make a pipeline (static counts of group barriers in the DXIL: 27 to 582, most in loops). Fourteen of them dispatch a group per emitter or per decal trail (or one group over one table), and are on by digest (`WIDE_PER_INSTANCE` in `emit/mod.rs`): the six dynamic-model emitter programs, a dynamic-edge count program, six decal trail programs and the decal heap defrag in groups of 128. Compiled and listed with `translate --validate --pipelines`; not run on the card, so their cost is an argument (small dispatches), not a number. Left out: the two hair shadow masks and the two water volumetrics (a group per 8x8 screen tile, real wave sums across the tile), and the two decal programs in groups of 512 (spinning meetings, unchecked). A bisect of the 25 ms is still open: run with `WIDE_LAST=1` and leave single digests out with `VICTORY_LEAVE_OUT`.
- Telling the title a fence value early (`TELL_EARLY`) gained 1 ms and made lights flicker. It is out.
- `Play-VIctory.cmd` edited while a game runs in it makes cmd.exe read from the wrong place; edit it between captures.
- A "placebo" switch in every screen says what a pair is worth: with builds beside the run the noise of a pair is 2 to 3 ms, so a screen needs about 40 pairs to see 0.5 ms.
- Changing the translator makes the first run cold (2 to 4 minutes at 60 fps of loading screen); the keys that pass the title's menus must go on longer (`KEYS_UNTIL`).

Where the frame stands at 26 to 28 ms: `victory-submit` is the frame (its cycle is the period; 20 ms of CPU, the rest waits, most of them for the card). The list threads (95 ms a frame over six) are on its chain too: `LIST_FEWER` cost 4.4 ms. An added millisecond of card work costs 0.6 ms of frame, so the card is on the chain. The bus carries 5.6 GB/s, 225 MB a frame of it was the in-place windows.

## FPS on the evening of 29/11: the ledger (same method as "FPS at dusk")

Read this before measuring anything: a switch listed here was measured or tried. Level of the day: 26.0 ms (38.5 fps) in the release build (rel2), p95 34.7. Add a line per run, also for what failed.

On (p50 of pairs):

- `VICTORY_DECLARE_LEARNED` (a declared write covers only the 64 KiB pieces the compares ever saw change): -0.59 +-0.18 ms, CPU -3.5, submit -0.6 (h1, 33 pairs).
- `VICTORY_CARD_BEHIND` (the copies in card memory are prepared by the send thread): -0.36 +-0.21 ms, submit -1.2, CPU +1.7 (j1, 37 pairs).

Off, measured flat or worse (do not try again without a new reason):

- `FRONT_AHEAD` (refreshes ahead of the submitting thread): +0.32 (f2) and +0.63 ms (i1): submit -1.1 and CPU +5.5. The cores are the limit, so moving work to another thread costs more than it gives.
- `FAULT_AHEAD=4`, `FAST_POLL=8`: -0.02, -0.04 (h1). `TWINS_WRITTEN_FLAG`: -0.04 (j1).
- `UNDER_SERIAL` -0.14, `UNDER_CHUNK` -0.03, `RESET_AT_LAND` +0.21, `TAKE_COPY_POOL` +0.24, `CUT_FOR_APART` +0.26 (m1, 37 pairs, noise 1.6).
- `ASYNC_COMPUTE` +0.62, `LT_VIEW_CACHE`, `LT_FIRST_USE_MEMO`, `LT_RETIRE_COARSE` 0.0 (ac2).
- `TITLE_WIDE` (the title's threads on every processor): +0.18 (d4), -0.07 (d8). `TITLE_RECORD_WIDE` -0.08 (d4), +1.17 (d8).
- Ablation (abl2, branch claude/ablate): leaving out the stale test or the refreshes ahead of a submission does not shorten the frame (-0.04, +0.18). Cutting the CPU of victory-submit by 1 ms gives 0.3 ms of frame.

Runs that gave nothing: e1 (cold cache, never in the world: use `KEYS_UNTIL=200` after a translator change), f1 (crash of the first FRONT_AHEAD, a lock taken twice), g1, g4 and ac1 (never in the world).

What the frame waits for (ETW p6-1129-1804, 29.4 ms with the trace on; critical path 63 % running, 24 % runnable without a core, 13 % waiting):

- victory-submit is 72 % on a CPU and 21 % blocked (the largest wait is the join of the refreshes), yet it is only 4 ms of the critical path; the title's own threads are 6.4 ms running and 4.6 ms waiting for a core.
- title-main waits about 9 ms a frame for one of its own threads, which waits for the title's workers and for mapping and unmapping of views.
- A kernel worker is 4.5 ms of the path. It is Windows rebuilding large pages (`MiRebuildLargePages` -> `MiTradePage` -> `MiTrimSharedPage` -> `MiTrimSection` -> `MiViewMayContainPage`): to move a page of our section it walks every view of the section, and the title's 6 GiB section has about 100,000. It held a core for 11.4 of 16.8 s, and mapping calls of the title wait for it. It comes and goes between runs (p4 and p6 have it, p2 and p5 do not), so it explains part of the drift between runs that were alike.
- `VICTORY_SECTION_MB=16` (a section of 16 MiB each instead of one of 6 GiB) cut it to 1,295 samples from 11,191 (p7-1129-1823 against p6); frame p50 28.7 against 29.4 ms with the trace on, one run each, so the gain is not proven. Memory in use was 18.0 GB against 15.7, not explained. Next: a pair of runs without the trace.

Later the same evening (quick builds, level 26 to 27 ms):

- `SECTION_MB=16` on by default: two runs each, p50 27.7/p95 54.8 without, 27.4/37.8 with (sec0, sec16).
- Causal slopes (burn1, 29 pairs, a spin of 100 us put in a thread): submitting thread +2.5 ms of work gives +1.19 ms (0.48 per ms); list threads +25 ms gives +0.76 (0.03 per ms of CPU, the same slope as CPU anywhere); the title's render thread +1.6 ms gives +0.10; the landing thread +1.3 ms gives -0.10. Card time has 0.36 per ms (earlier runs). So the frame is the submitting thread, the card and the CPU total, in that order; the title's render thread and the landing are off the chain. 16.7 ms needs all three cut a lot.
- `FRONT_JOINT` (one pass of refreshes for the groups standing in the line): +2.15 +-0.18 ms, submit +2.97 (fj1, 27 pairs). Why (fj2, diagnostics): 5.5 passes a frame over 9,400 distinct copies, only 1.2 times fewer than asked one by one. Groups: 20 a frame, 17 ended by another queue's entry; parts not joined: 7.8 memory value not met, 4.1 nothing behind, 2.8 reads what is written, 2.0 most parts, 1.0 most lists.
- `FRONT_AHEAD` again (fa1, diagnostics): 62 of 254 lists begun ahead, 16 to 19 ms of other threads, and the submitting thread still had 7,000 to 8,000 of 10,000 spans to do; 2,300 to 2,900 folds are of copies shaders write.
- ag1 (35 pairs, nine switches): `PRESENT_BEHIND` -0.14 (p95 +2.0, off), `TABLE_REST` -0.13 (0 hits, CPU +5.9: does not work), `STEPS_LEAN` +0.03 (submit -0.41 +-0.13, on), `LATE_POKE_BATCH` +0.05, `HEAP_PASS_CLAIM` +0.13, `VIEWS_PERSIST` +0.17, `TABLE_KEY_WANTED` +0.19 (submit +0.5), `HEAP_KEEP_FREE` +0.20, `MAP_RUNS` +0.25 (p95 +2.0).
- `JOIN_QUEUES` with `JOIN_PARTS=16 JOIN_LISTS=96 STEPS_LEAN=1` (jq1, 29 pairs): -0.21 +-0.17 ms, p95 +1.06 +-0.68, CPU -1.2, submit -0.98 +-0.11 (16.4 ms of CPU a frame).
- Profile-guided build (scripts/pgo.sh): f-pgo1 29.2 against f-head1 30.0 ms p50, pgo1 29.7 against 32.1; p95 worse. For a final build only.
- Where the list threads' 103 ms of CPU a frame go: `State::tables` 62 % (6,000 fresh tables, 40,000 named slots a frame; 17 us a draw), `make_listed_with` 27 %, drop of the tables' parts 12.6 %, locks 13 %.
- The card: our own passes are some 2.5 ms of 24 to 25 ms busy; the title's are 13.9 ms in 6,000 indirect commands and 6.5 ms in 1,171 dispatches; 137 MB a frame of shader reads cross the bus.

The title's own numbers (quality.rs), late that evening:

- lod1 (27 pairs, level 27 ms): `LOD_SCALE=0.5` -2.95 +-0.44 ms, p95 -7.6, CPU -42, draws -985 of 4,632. The foliage class -0.43 +-0.43, a second class -0.47 +-0.42, `CASCADES_MAX=2` -0.04 (no effect on draws).
- vb1 (40 pairs, base LOD 0.5, level 24.5): LOD 0.3 against 0.5 -0.86 +-0.17 (draws -467, CPU -16); vehicle LOD bias, decals, particle shadows, volumetric raymarch, particles + ambient: all within +-0.11 (decals -150 draws, not seen in the frame).
- Plain runs (one each, LOD 0.5): set1 24.3, set2 24.1; LOD 1 26.1 (4,837 draws); LOD 0.3 23.9; groups of `TITLE_SETTINGS` (mirror, water, shadows filter, motion blur, GI and others) 23.8 to 24.9: flat. `textureQuality`, `volumetricsQuality`, `waterQuality`, `anisotropicFiltering`, `grassLod` have no reader; shadow size 1 is already the smallest.
- fb1 (45 pairs, base LOD 0.5 + STEPS_LEAN, level 24.1): `JOIN_QUEUES` (parts 16, lists 96) -0.41 +-0.14, p95 -0.99, CPU -3.6, submit -0.87: on. `TABLE_LEAN` -0.21 +-0.14, list -2.6: on. `VIEW_SERIAL` -0.16, p95 +1.07: off. `TABLE_REST` (new key) -0.05, `GROUP_PASS` +0.11 (ours -1.2), `LAND_SERIAL` +0.12: off.
- The card at LOD 0.5 (gt1, diag, `TIMING=lists`): 16.4 ms of lists busy a frame; at LOD 1 17.2 (gt2). `TIMING=lite` (gtl): 112 commands are 11.5 ms, the longest 1.1 ms; nothing stands out. Windows are already in card memory the CPU maps (2.1 GB).
- The submitting thread stands 0.0 ms with nothing to do (gtl: 28.3 of 28.4 ms in the diagnostics build): it is the frame there. Its parts: steps of the lists 13.4, card copies 6.1, asking the write watch 3.1, bytes under flights' writes 2.4, planning 1.9.
- p8 (ETW): that thread 69 % on a CPU, 23 % blocked (joins of the pool 2.4 ms a frame, the sender before a present 1.6); 517 wakes a frame. The title's recorders are preempted 23 % of their time, but their priority and processors were measured flat twice.
- A frame at LOD 0.5 (replay capture): 3,860 indirect calls (2,200 the G-buffer, 574 shadows, 330 depth, 206 a 64x64 cube, 190 at 480x270), 2,002 dispatches of which some 640 ours, 1,300 barrier calls. The replay hangs the card (ClearUnorderedAccessViewUint is not recorded).

The fences at the send (`VICTORY_EARLY_SIGNAL`), late that evening. Base of all these runs: LOD 0.5, STEPS_LEAN, JOIN_QUEUES 16/96, TABLE_LEAN; level 24.0.

- b0 (that base alone) 24.0 ms p50, p95 34.1; all1 (+LIGHT_LOCKS, SECTION_CONTIGUOUS, XMA_IDLE_WAIT=6, PIPELINE_WAIT_SELF) 24.7/35.6: flat. ln1 24.2/36.2: the submitting thread works 921 to 950 of 1000 ms.
- es1 (value 2, 19 pairs): p50 +0.09, p95 -4.57 +-0.74, submit CPU +1.93. es2 (value 1, 15 pairs): p50 +0.35, p95 -5.96 +-1.52, submit +2.2 (the wide threads give it back, -3). Why: the title and the submitting thread took turns through the title's fence waits; with it the title is ahead and waits 9 ms a frame at presents and 6 for room in the line.
- es3 (19 pairs, EARLY_SIGNAL in the factorial): PRESENT_BEHIND -0.53 +-0.15, FRONT_AHEAD -0.04 (CPU +5), GROUP_PASS +0.17. Best group EARLY_SIGNAL + PRESENT_BEHIND: mean 23.75 ms against 26.0 without either.
- es4 (20 pairs, EARLY_SIGNAL and PRESENT_BEHIND on): SUBMIT_HIGH -0.39 +-0.13; UNDER_SERIAL, UNDER_CHUNK, WIDE_JOIN_ATOMIC, WIDE_LAZY_WAKE, WIDE_CHUNK, SUBMIT_SCRATCH all within +-0.22; BURN_SUBMIT +2.32 ms of CPU gives +1.38 (0.6 per ms, was 0.48). Run level 23.1 ms, p95 30.1.
- fk1 (with the bound of one frame, 16 pairs, agents' builds beside it): EARLY_SIGNAL -1.13 +-0.24, PRESENT_BEHIND -0.19 (p95 +2.2), SUBMIT_HIGH +0.27; flicker meter 0.011 against 0.005 grey levels: no flicker.
- es5 (21 pairs, builds beside it): WIDE_SPIN_ON +0.81 (CPU +21), JOIN_MORE +0.45, WIDE_MORE, LAND_SERIAL, VIEW_SERIAL flat.
- esd (diagnostics, all of that): 25.0 ms, p95 28.9; 13.3 groups a frame; the submitting thread worked 23.9 ms: asking 3.4, bytes under flights 4.4, steps 11.1 (refreshes 6.1, 60 made one at a time before shader writes 2.4), card copies 2.4, planning 1.3; the card idle 5.7 ms. 9.8 groups end as the next part reads what they write.
- es6 (26 pairs): `ASK_BESIDE` -0.09, `STALE_LEAN` -0.03, `STEPS_WALK` 0.00, `WRITES_FRONT` +0.08 (p95 +1.1), `REFRESH_PIECES` +0.19; the submitting thread's CPU unchanged by all five: removed again (commits 5434d963, 97756a75, reverted).
- es7 (25 pairs, level 23.2, p95 30.6): `JOIN_READS` -0.39 +-0.13, p95 -1.92 +-0.64, submit -0.18: on. `JOIN_QUEUES` -0.77 +-0.13 (it was -0.41 before the fences at the send), submit -0.64. `TABLE_LEAN` +0.16 +-0.13, list CPU -2.2. Best group JOIN_READS + JOIN_QUEUES: mean 23.6.
- p9 (ETW, 588 presents in 17 s): the submitting thread 77 % on a CPU, 21 % blocked; 496 wakes of other threads a frame by it. Of its CPU: refreshes in front 19 %, bytes under flights 18.9 % (10.3 % before the fences at the send: more flights in the air), asking 13.8 % (GetWriteWatch 11), steps 12.7, plan of card steps 7.7, card copies 7.1. The kernel side of its fork-joins (wakes and waits) is some 19 % of it, 3.6 ms, but every other way to fork measured flat or worse (es4, es5).

- dl1 (the launcher's defaults at 868de20e, plain quick build): p50 22.7 ms (44.1 fps), p95 28.3, p99 36.0, no freeze, no warning.
- lc1 (20 pairs, level 23.5): `LANE_CORE` (the submitting thread alone on a physical core) -0.12 +-0.14, p95 +2.9, CPU -15.6, submit -1.67. ht1 (24 pairs): `HELPER_TOP` (its helpers at time-critical priority) +0.09, p95 +3.1, submit -1.5; `LANE_CORE` +0.15. Both removed. `SUBMIT_HIGH` -0.02 in lc1, p95 +1.17 +-0.75.
- dp1 (21 pairs, level 23.1): `DECLARE_PAGES` (a declared write covers only 4 KiB pages the landings ever saw change, +-1) -0.18 +-0.15, ours -0.57, 0 misses: on. Slopes: `BURN_LIST` +25.6 ms of CPU gives +0.42 (0.017 per ms); `BURN_CARD` +4 ms of the card gives +0.44 (0.11 per ms, was 0.36). So the card is no longer the wall, the list threads are not either: what is left is the time the submitting thread takes from group to group (0.6 per ms).

After the power cut of 21:07 (the PC lost power, no bugcheck; Process Lasso came back with the boot and was stopped again; the dev drive E: did not mount, builds went to D:):

- p10 (ETW, defaults of 868de20e + `DECLARE_PAGES`): the submitting thread is the frame: 17.9 ms of CPU and 4.5 ms standing of 22.8 (1.66 at the join of the refreshes, 1.05 at the one under flights, 0.28 fills, 0.16 takes). Of its CPU: refresh_front 19.3 %, ask_once 14.3, run_deferred 11.1, card_before 10.2, stale_from_spans 10.1, card_steps 5.9, cut_for 3.9, take_along 3.2, group_reads 3.1, copy_spans 2.7, unfold 2.2. The card: 100 W of 220, 77 % busy, 6 ms idle a frame, 4.7 of them behind that thread.
- `CARD_BEHIND` did nothing any more: with larger groups nearly every group has a copy at its place (26 a frame) and such a group prepared its card copies itself.
- fa3 (27 pairs, new base): `FRONT_AHEAD` +0.30 (CPU +5.9, ours +7.8, submit -0.73): off. `DECLARE_PAGES` +0.14, `CARD_BEHIND` -0.08: flat.
- What offloading the lane teaches (LANE_CORE, HELPER_TOP, PLACED_BEHIND): its CPU falls by 1.5 to 2 ms and the frame does not move, because it then stands for what was handed over. Only work taken away altogether, or an exact test in place of a wait, shortens the frame.
- `VICTORY_MARKS` (crates/victory-gpu/src/fresh.rs): the title has handed over the whole frame when the lane begins it, and each of the ten groups asked about and refreshed the same copies again (the title's 182 MB heap 18 times a frame, 4.75 ms). A copy whose last pass is younger than the title's call is left out. Diagnostics: dg1 (without) lane 24.5 ms of 25; dg4 (with, and `PLACED_BEHIND`) lane 18.7, frame p50 21.2 ms (47.2 fps), card idle 2.9 ms, the 182 MB heap off the list of the dearest copies.
- mk2 (22 pairs, quick build): `MARKS` p50 -0.23 +-0.22, submit -1.98, but p95 +5.44 +-0.74; `PLACED_BEHIND` p50 -0.05, submit -1.47, ours +2.07. **The owner saw textures flicker in this run**: one of `MARKS`, `PLACED_BEHIND`, `DECLARE_PAGES` (all three were on) shows old bytes. All three are off in the launchers. Flicker meter: fk3 (defaults of the same build, all new switches off) 0.006 grey levels, clean; fk2 (MARKS, PLACED_BEHIND and DECLARE_PAGES flipped) 0.064 in the phases with and without each, so the meter does not name one and stale bytes outlive a phase: run each alone. fk2 p50: MARKS -0.73 +-0.18 (p95 +10.9), PLACED_BEHIND -0.17, DECLARE_PAGES +0.07.
- Where to look for the flicker of `MARKS`, in this order: (1) `fresh::by_eop` says "the card's order" for a label the CPU set again to the value a bottom-of-pipe write had put there: raise for every value wait met in memory instead (the counter "raised by values" was 413 a second without it, 49 with it, and most of the gain came with it); (2) the span a pass takes is widened to the last one's (`Taken::span`) for copies not asked of the kernel; (3) `by_queue` for fences; (4) our writes not noted with `fresh::own` (memory written by the kernel for DirectStorage after the title's call). Test each with `flick.sh`, one at a time.
- Agents' branches merged, all off by default, compiled, none run in the game yet: `STALE_BESIDE` (the pass under flights on a thread of its own), `FILLS_BESIDE` and `WRITES_BESIDE`, `PLAN_ONCE` (check with `PLAN_CHECK=1`), `TABLES_FAST` (texture views persist across recordings), `REST_LEAN` (descriptor pools, XMA idle wait 6 ms). Next run: all of them in one factorial.
- Once the lane is under 19 ms the card is the next wall (18 ms busy of 21.2).

Not measured yet: `FAST_EVENTS=1` (load time, separate runs), `PAIRED_LANES=1` (load time, `KEYS_UNTIL=200`, look at the picture), `FILL_TITLE`.

### Follow-up on 29/11: isolated MARKS and capture fidelity

The main checkout was behind the reported head; it was fast-forwarded to `acd2d176`. The unmodified head was built from the clean `fps-optimization-aggressive-fc0ec9` worktree with `--profile quick --features ab`, and the candidate in another target directory. E: was still absent, so both builds used D: for their intermediates. No builds ran beside these captures. ProcessGovernor was stopped. Frame generation was off, the interval was 16.667 ms, and each process restored only the benchmark save.

These runs used 90 s before the measure, then 60 s with a 160x90, 30 Hz grey desktop recording. The three suspected switches and the six untested agent switches were explicitly off except for the switch named below. `VICTORY_PLACEBO` supplied phase markers only. Frame times here include recording overhead and are not final release evidence:

| capture | configuration | p50 / p95 / p99, ms | whole-window flicker | first 20 s flicker |
|---|---|---|---|---|
| `iso-base1-1129-2249` | original, all suspects off | 25.3 / 38.7 / 52.0 | 0.005 | 0.0046 |
| `iso-marks1-1129-2252` | original, MARKS alone | 24.6 / 43.5 / 49.9 | 0.129 | 0.0946 |
| `iso-marks-fixed1-1129-2257` | MARKS with conservative wait provenance and kernel completion notices | 24.2 / 43.0 / 50.9 | 0.052 | 0.0120 |

The owner identifies hair, bushes and tree leaves as the visible flicker. The original MARKS run raises the reduced-screen meter without PLACED_BEHIND or DECLARE_PAGES, but the later native-resolution check below disproves treating the all-off meter as a clean image. The first correction reduces the meter but does not qualify MARKS to be enabled. Video inspection found that the title changes camera views after about 25 s of the measure once the menu-key script stops. The first 20 s hold the initial view in all three runs; the last column applies the same reversal meter to that interval. Later camera views differ, so whole-run frame levels are not a controlled speed comparison. Subsequent runs keep the synthetic menu/sprint button pulses through the measure and disable physical mouse input in the benchmark process to keep its view stable; this must be checked from the resulting recording.

The first MARKS correction removes historical GPU-value provenance (`by_eop` and `by_queue`): a CPU may publish the same value again after newer data. It also invalidates the affected aliases when kernel/DirectStorage writes finish, including paths without page/texture notices. The GPU's own landing path retains its self-copy exemption. Two queue regression tests and the completion/alias regression test passed. A further race was found while reviewing the join: its provenance query and the query that accepts the wait were separate, so publication between them could consume a wait without advancing freshness. The acceptance must carry the observation that allowed it to proceed; its fix and runtime validation are in progress.

Replay now records and plays both ClearUAV forms with the CPU descriptor snapshot, the GPU heap version, resource, raw values and rectangles. The GPU integration test reproduced the cleared buffer and texture exactly on the high-performance adapter, including repeated replay; 30 replay module tests passed. Old captures with omitted ClearUAV or enhanced Barrier calls are refused before GPU execution. Enhanced barriers were not recorded in that old game dump, which remains unusable for trustworthy GPU timing; the ClearUAV fix alone is not proof of its TDR's cause. The enhanced support implemented later below requires a fresh capture.

The next candidate closes the wait observation/acceptance race at both the head and the join. Remapping now invalidates MARKS after the mapping callback and again when the physical alias is registered, outside the guard lock. A retained `Arc<Shadow>` previously kept certifying the old backing. `armed` also follows the actual switch interpretation and A/B membership; previously an A/B-only MARKS could skip work without collecting its ownership notices. Twelve queue tests, two stale-page tests and two kernel/remap notice tests passed. The notice tests also passed in a fresh process with `MARKS=0` and MARKS named only in `VICTORY_AB`.

With key pulses maintained through the measure, the video confirmed a stable view throughout `still-base1`. All runs below still include the grey recording. The pixel column is the existing `flickpx.py` reversal sum per recorded frame in its fixed game-region ROI; it is a second check, not a spatially registered image comparison:

| capture | configuration | p50 / p95 / p99, ms | tiled flicker | pixel reversal sum |
|---|---|---|---|---|
| `still-base1-1129-2310` | original, suspects off | 23.9 / 32.7 / 41.8 | 0.012 | 723.6 |
| `still-marks-fixed2-1129-2314` | all MARKS fixes, MARKS alone | 24.2 / 41.0 / 47.3 | 0.038 | 1317.4 |
| `still-placed1-1129-2317` | original, PLACED_BEHIND alone | 24.4 / 40.1 / 45.5 | 0.036 | 1467.9 |
| `still-pages1-1129-2320` | original, DECLARE_PAGES alone | 24.0 / 33.0 / 42.3 | 0.015 | 914.5 |
| `batch-check1-1129-2324` | candidate, six pending switches plus two below and DECLARE_PAGES; PLAN_CHECK=1 | 24.2 / 34.8 / 43.1 | 0.036 | 1826.8 |

No crash, freeze or PLAN_CHECK divergence was reported in these five runs. They do not establish a speed gain. MARKS remains off: its tail and the visual meters still fail the comparison. PLACED_BEHIND is not approved either. DECLARE_PAGES was close to the base in this scene, but remains off pending a useful measured gain and validation; its learned write bounds still have the limitation above. The batch's visual variation needs isolation before its switches can be enabled.

Two additional candidates are off by default and live in the A/B: `STALE_PAGES_LINEAR` walks the ordered, unique write journal with a cursor instead of a binary search per page; its pure test matched the prior algorithm for 31,488 combinations plus an empty copy. `COMPARE_QUIET` omits only clocks/counters consumed by `host::late_line`, only outside diagnostics, with one decision carried through each merge's jobs. It does not remove comparisons, copies, budgets or stamps. Independent code review found no open issue in these changes or the remap lock order. No speed gain is claimed for them yet.

The factorial must run without PLAN_CHECK to measure PLAN_ONCE's production cost. With REST_LEAN=1 in the environment, XMA idle 6 ms is fixed at startup; its live factor measures descriptor-pool scheduling and the slowmake watchdog clocks, not the audio setting. A workspace rustfmt check reported broad differences in untouched baseline files; no bulk formatting was applied.

`factors1-1129-2330` completed 200 s of measure, with the stable camera and grey recording, PLAN_CHECK off and MARKS/PLACED_BEHIND fixed off. It had 7,804 measured frames: p50 24.4 ms (41.0 fps), p95 35.5, p99 43.5, maximum 60.9; no freeze or crash. The fit below uses 49 median pairs and 50 tail/CPU pairs after phase 30; uncertainty is one standard error. The early partial result for STALE_BESIDE (-0.43 ms, 19 pairs) did not hold at that size in the complete run:

| factor | p50 effect, ms | p95 effect, ms | submit CPU effect, ms |
|---|---|---|---|
| STALE_BESIDE | -0.16 +-0.09 | -0.02 +-0.68 | -0.96 +-0.10 |
| FILLS_BESIDE | +0.12 +-0.10 | -1.46 +-0.74 | -0.57 +-0.11 |
| WRITES_BESIDE | +0.48 +-0.10 | -0.13 +-0.77 | +0.29 +-0.11 |
| PLAN_ONCE | +0.10 +-0.10 | +0.05 +-0.74 | -0.03 +-0.11 |
| TABLES_FAST | +0.04 +-0.10 | -0.09 +-0.74 | -0.14 +-0.11 |
| REST_LEAN (live part only) | +0.16 +-0.10 | +0.98 +-0.74 | +0.26 +-0.11 |
| STALE_PAGES_LINEAR | +0.19 +-0.09 | -0.78 +-0.71 | +0.15 +-0.10 |
| COMPARE_QUIET | -0.05 +-0.10 | +0.13 +-0.73 | +0.08 +-0.11 |
| DECLARE_PAGES | -0.02 +-0.10 | -0.62 +-0.78 | +0.25 +-0.11 |
| PLACEBO | +0.00 +-0.10 | -0.01 +-0.73 | +0.20 +-0.10 |

No switch earned a default change. WRITES_BESIDE is a regression here. STALE_BESIDE again takes work off the submit thread without a useful proven frame gain. The two new shadow.rs experiments (STALE_PAGES_LINEAR and COMPARE_QUIET) were removed after this result; their equivalence tests passed before measurement, but there is no benefit to keep. Tiled reversal mean was 0.030 (worst tile 0.486); individual factor differences were small and do not resolve the batch's visual variation. A true release build without video overhead is the next level check; these quick/ab results do not establish 60 fps.

### Native-resolution check and release level

`rel-union1-1129-2342` used the true release profile (thin LTO, one codegen unit, with the A/B feature), no video, PREP_WORKERS=1, and the three suspects and pending agent switches off except STALE_BESIDE in the A/B. It measured 23.2 ms p50 (43.1 fps), 33.0 p95, 39.9 p99 over 5,359 frames, no freeze or crash. From phase 74, 42 comparable pairs gave ASK_UNION -0.03 +-0.10 ms p50 / +0.42 +-0.66 p95, STALE_BESIDE +0.08 +-0.11 / +1.41 +-0.75, placebo -0.06 +-0.11 / -0.17 +-0.75. Neither switch is enabled. ASK_UNION preserves the fallback for a kernel refusal, but its bookkeeping change did not shorten this frame.

The release screenshot exposed a capture defect: the launcher opened a live log window over the game. The 160x90 desktop recordings and fixed pixel ROI included that terminal and other desktop changes. Their reversal values are observations of the screen, not proof of mesh correctness or the cause of flicker. capture.sh now leaves the log in its file and defaults LOG_WINDOW to 0, retaining an explicit override. New visual captures crop the game client at native size; the old meters must not be used to approve image quality.

`paired-before1-1129-2354` recorded 20 s of the 1904x1040 client at 60 Hz, with the three suspects and all new performance candidates off, PAIRED_LANES=1 and SHADER_HOT=0. Consecutive native frames at 4 s show the whole hair mesh disappearing and returning; the palm canopy disappears in the same frames while its trunk remains. This is direct evidence of severe flicker with MARKS, PLACED_BEHIND and DECLARE_PAGES off. The run had no freeze/crash; its 24.8/41.7/47.1 ms frame quantiles include video overhead and are not a performance comparison.

An additional relay defect was corrected before that capture: a bottom-of-pipe prediction remained in in_hand after its value was published and woke the title. The title could reset/reuse the label while the old prediction still accepted the next wait. Each relay write now retires its own prediction before publication, with LINE released before writing/waking. Five relay tests passed, including real 32/64-bit publication/reset, and independent review confirmed the one-to-one write order. The current visual defect persists with that fix.

DECLARED_SUMMARY is a new off-by-default A/B candidate: it keeps original GPU-write tuples in the existing per-list summary and visits those instead of every step at submission. It preserves copy identity, order, duplicate handling and dynamic learned ranges, and falls back for missing/incomplete summaries. Twelve summary tests passed, including three new cache/fallback/invalidation cases; no performance result yet. MARKS also remains off: with VIEW_GUARD=0 its alias enumeration has a residual correctness limitation, and none of the preceding tests authorize that combination.

The paired shader audit found a separate contract violation: a per-lane block guard can exclude the source lane of a later WaveReadLaneAt. The [DirectX contract](https://learn.microsoft.com/en-us/windows/win32/direct3dhlsl/wavereadlaneat) leaves an inactive-source result undefined, whereas the [AMD RDNA2 ISA](https://docs.amd.com/api/khub/documents/Et~wpu9g~Ffl7d9q0QZ~Og/content), section 12.12, specifies that V_READLANE_B32 ignores EXEC for its register read. Two synthetic GPU tests failed with the old guard (inactive lanes 31/63, and a disjoint producer region); a third first-lane control passed. Replacing the block guard with WaveAnyTrue(m[0] | m[1]) made all three pass on the high-performance adapter, preserving the original bank masks for stores and atomics. Independent review checked the native instruction offsets and expected results. The broader wave64_tests module passed 33 tests, with three existing cases returning early for unsupported wave64 programs. Shader Host now selects the high-performance adapter, matching the main GPU host, with the previous default as fallback. The current gt.sh forces PAIRED_LANES=0, but it was modified after the old GPU measurements, so its present contents do not establish the flags of those older runs.

`paired-after1-1130-0006` proves that the guard fix is not sufficient to fix the visible defect. The native video still shows a whole palm canopy disappearing and returning in consecutive frames. The user independently reported severe flicker in the opening flight over the beach and in the stationary scene. The hair region was covered by the browser during this recording, so it supplies no hair comparison. The external video helper will keep the owned game window above other windows only during its 20-second recording and restore its prior topmost state afterward.

That run was the first scene warmup after the shader source change. The global preload contained 185,478 pipelines and estimated another 17 minutes; its owned process tree was stopped after shader translation and 221 seconds of partial pipeline warming. The launcher's PRELOAD_ONLY block incorrectly returned success because of early expansion of ERRORLEVEL; the printed "preloaded" line is not evidence of completion. The scene measured 23.5/34.9/44.0 ms p50/p95/p99 over 5,241 frames, no freeze or crash; this includes video and warmup and is not a final performance level. In 40 A/B pairs wholly within the measurement window after excluding the first 30 seconds, DECLARED_SUMMARY was +0.01 +-0.11 ms p50, -0.15 +-0.85 p95, -0.01 +-0.09 submit CPU, +0.27 +-1.14 total CPU; placebo was -0.02 +-0.11 p50. There is no demonstrated gain and it stays off.

Reanalysis of `rel-union1-1129-2342` using only complete phases inside its exact measurement window retained 54 pairs: ASK_UNION -0.06 +-0.08 ms p50 / +0.71 +-0.67 p95; STALE_BESIDE +0.12 +-0.09 / +0.81 +-0.71; placebo +0.01 +-0.09 / -0.15 +-0.71. This agrees with the earlier 42-pair conclusion: neither is enabled.

### Paired isolation and loop regression

`paired-off1-1130-0017` changed PAIRED_LANES to 0, with the same shader-hot and suspect switches off. Hair and the palm canopy are present and stable in the consecutive native frames at 4 seconds. The character moves later in the video, so the quantitative comparison uses only the first 8 seconds. A 170x130 crop of the canopy at client coordinates (1550,360) was scored by its mean green-minus-red value: the visible foliage and the exposed sky form separate ranges in the paired-on clips. At a threshold of -23, the two paired-on videos had 139/480 and 103/480 samples below the threshold; paired-off had 0/480 (minimum -18.82). This is a diagnostic for that region, supported by the native images, not a general quality gate. It strengthens the link to paired translation; the alternative path still needs full pass-coverage validation before it could become a default. The run measured 23.1/28.3/35.8 ms p50/p95/p99, no freeze or crash; its video and first-use compilation make it unsuitable for claiming a paired performance gain.

Two more synthetic paired tests then reproduced independent failures on hardware, with the three earlier tests still passing. A dynamic READLANE index must use its low six bits: indices 64/95 with seed 100 produced 132/163 instead of 100/131. In a loop where each lane exits after 64-lane iterations, a still-active lane must read the final saved VGPR of a lane that already exited. Instead, lane 0 read 195/227 rather than 164/164 with seed 100: exited lanes' arithmetic continued changing their register values. The test includes partial and empty outer masks and wrapping seeds; offsets and oracles were independently reviewed. These results precede the corresponding production fixes.

The no-gain DECLARED_SUMMARY experiment was removed, including its helper, metadata and three tests; the summary module is again unchanged from HEAD. The other host correctness fixes remain. PRELOAD_ONLY now uses `exit /b` without early expansion of ERRORLEVEL: a fake child returning 37 reproduced the old launcher returning 0, while the corrected block returned 0, 37 and 123 exactly. No game was needed for that launcher check.

### Follow-up on 30/11: corrected paired regressions, live defect still open

Three confirmed paired translation defects now have production corrections:

- The joint block guard uses `WaveAnyTrue(m[0] | m[1])` so lanes needed as READLANE sources remain present. Stores and atomics still use the original per-bank masks.
- READLANE indexes use `index & 63`, including dynamic scalar indexes, before selecting a bank and physical lane.
- Cross-lane reads in divergent loops preserve dormant VGPR values after a lane exits. The paired lowering retries with wave-wide control where needed, retaining masked register writes and the loop's saved values; arithmetic in later iterations must not overwrite the register a still-active lane reads from an exited lane.

The two added regressions failed before the latter two corrections in retained command session 34910, while the three earlier paired cases passed. After the corrections, all five paired GPU regressions passed in session 62184. The broader `wave64_tests` suite reported 35 passed in session 82116; three already-existing cases returned early because their programs were not supported as wave64, so those three are not hardware coverage. The paired tests were reviewed independently, including native instruction offsets, masks and byte-exact oracles. They establish the synthetic translator fixes; they do not establish that the title's flicker is corrected.

`paired-loopfix1-1130-0028`, with the paired fixes, still has visible flicker, also reported by the owner. Its existing `report.md` and `issues/paired-loopfix1-run.txt` agree on p50/p95/p99 **26.1 / 34.5 / 46.5 ms**, maximum 73.1 ms, over **1,669 frames** in the 145-190 s measurement window. There was no recorded freeze, crash or device loss. This was a diagnostic run with scene warmup and a 20-second, 60 Hz recording of the 1904x1040 game client; it does not approve a final FPS level or a speed gain. No GPU timing line was captured in that window. Evidence remains outside the repository at `<data dir>\profile\paired-loopfix1-1130-0028` and `<data dir>\issues\paired-loopfix1-run.txt`.

The owner requested a concrete link from the disappearing meshes to runtime log evidence. The next investigation must identify the responsible live draw, pipeline and inputs in affected frames. Additional synthetic shader hypotheses alone do not identify which recorded operation removes the hair or canopy.

An opt-in indirect probe is implemented, off unless `VICTORY_INDIRECT_TRACE=<folder>` names an external folder. `VICTORY_INDIRECT_TRACE_FILTER` selects shader hashes, `pso:hex`, or `*`. A `go` file starts the bounded window; `started.txt` records its first frame label, exclusive end label and Unix time. The `FRAMES`, `SAMPLES`, `PER_FRAME` and `RECORDS` suffixes under `VICTORY_INDIRECT_TRACE_` default to 8, 64, 8 and 4, with caps of 32, 256, 32 and 16. Log records carry recording and consumption frame labels, list/recording identity, indirect ordinal, pipeline/shader identities, raw source arguments at consumption, executed arguments, source/executed counts and truncation. They also flag zero, invalid-under-guard, changed/clamped, reuse and ambiguous associations. The raw source is sampled at consumption; it is not necessarily the input previously read by a batched/windowed clamp. Optional `VICTORY_CAPTURE` images can cover the same recording-label window and can add a present wait. These labels and bounded samples must be checked against the actual faulty image before assigning a mesh cause. At this entry the candidate filters had not been demonstrated in a live trace; the targeted results and explicit present identity are recorded below.

Enhanced replay support is also implemented: GLOBAL and BUFFER groups preserve original group/barrier order, sync/access scopes, resource identity, offset and size. The player requires device support and rejects TEXTURE or unknown groups before creating the replay device, including unsupported layout changes observed before arming. Listing, flow, timings and barrier-only paths retain enhanced commands; legacy barrier merging cannot cross them, and clamp batching leaves those lists intact. New wire/preflight tests and a synthetic record/replay dependency fixture are in place; the fixture checks the buffer bytes copied after a compute-to-copy BUFFER barrier, plus mixed GLOBAL/BUFFER groups and both whole-buffer size forms. Static review found no blocker. At this entry the probe and enhanced replay gates are running sequentially in session 94169; their test/build results and live capture/replay validation are still pending. Neither diagnostic implementation is evidence that the game defect or the 60 FPS goal is resolved.

### Live D3D12 errors, recorder memory pressure and corrections

Session 94169 completed: three probe tests, 32 replay tests and the synthetic record/replay integration test passed; the enhanced GLOBAL/BUFFER fixture ran on hardware and its image and buffer oracles matched. The quick-diag executable built. The integration fixture still emitted D3D12 538 and 1003, so passing its byte oracles did not constitute a clean debug-layer gate. Its older `--one-submit` experiment also emitted 527 because removing submission boundaries removes implicit state decay; that mode is not approved for real-capture diagnosis.

`indirect-live1-1130-0051` used D3D12 debug, the bounded indirect probe and a two-frame recorder. The owner reported no hair or foliage flicker, but about 23 FPS. Its measured 338 frames had p50/p95/p99 44.5/54.2/62.3 ms. These are instrumented timings, not a release regression measurement. The submission thread took about 42.3 ms per frame while reported GPU SM activity averaged 17.4%; the recorder drains submissions. Clean visuals under this scheduling are a synchronization clue, not proof of a fix. A native 1904x1040 video is in the external run folder.

The probe sampled 256 calls in frames 3786 through 3793, with no ambiguous association, truncated sample or invalid-under-guard arguments. There were 126 samples containing zero records and one raw/executed difference. That difference was a vertex/pixel draw, raw `[3,0,0,0]` versus executed `[3,238,0,0]`, with a previous clamp pass. The source was sampled at consumption, after that pass, and `clamp_input_unverified` was true: this does not establish a clamp defect. The broad filter also saw compute work; a shader census entry is not by itself proof that an indirect draw consumes it. Parsed summaries and transitions remain outside Git with the video.

The run crashed with a title access violation after system commit reached 51.5 of 51.9 GiB and available physical RAM fell to about 0.5 GiB. This is strong memory-pressure evidence, not a proven source-level diagnosis of the title's null write. The recorder had written about 3.24 GB of initial contents and 1.24 GB of deltas, but no `frame.bin` or `notes.txt`: the capture is incomplete and must not be replayed. CPU-visible buffers were retained as whole CPU baselines; write-combined buffers also had whole readback copies. Snapshot admission now estimates both, including readback packing and committed alignment, and requires 2 GiB of available physical/commit headroom. Baseline allocation is fallible. Admission failure writes `failed.txt`, stops recording and returns control to the title. This protects the title; it does not make the full recorder cheap enough for this machine. A concurrent resource publication cannot enter the allocation loop after its budget was calculated, and late resource pinning rechecks `watching` under the same mutex as completion's drain. Independent review checked those lock/retention paths.

The live debug layer reported these distinct defects, all before or independently of the bounded trace:

| ID | observed lines | cause and correction |
|---|---:|---|
| 538 | 7,198 | Placed buffer copies left their destination promoted to COPY_DEST before a same-submission SRV consumer. `place_copy` now returns it to COMMON; self-copies explicitly change their original buffer from COPY_SOURCE to COPY_DEST between the two copies. No CPU wait or extra submission was added. |
| 646 | 3,977 | Ambient roles that do not read depth bound the image's UAV to an SRV range. They now bind the existing permanent null Texture2D SRV; depth consumers retain their real SRV. |
| 1380 | 2,438 | Pool allocation tried small 4 KiB alignment on ineligible textures. It now checks the documented top-mip tile, format, layout and flag limits before asking the driver. |
| 645 | 2 | Descriptor heap probing tried 4M/2M entries before reading the GPU's 1M cap. OPTIONS19 is queried first, with a portable fallback if unavailable. |

The 52 old POOL52 error lines came from a diagnostic that decoded NVIDIA descriptors as AMD, inferred a heap base from historical minima, and treated a linear copy footprint as native placement. It was replaced with checks against the driver's resource allocation size/alignment, the allocated piece and the actual heap bounds. This verifies placement bounds, not GPU reads. Three 971 warnings were ordinary missing pipeline-library cache entries followed by pipeline creation. The 18,260 historical untranslated entries are not 18,260 new failures: negative keys include translator identity, and that run refused zero new translations. Deliberate probe WARNs are control records, not rendering failures.

The new same-submission copy regression first stopped at its fixture precondition (session 2062); with the launcher's card-buffer threshold it reproduced an invalid COPY_SOURCE destination (35107). After the production correction it passed on the high-performance adapter (57184), including upload-to-shadow, shadow-to-shadow and self-copy. That failed test also exposed recursive shutdown panics: the vectored write handler tried to initialize Rust thread tracing for a D3D12 debug-string exception after thread teardown. Non-memory exceptions now leave before tracing, retaining the safe-copy escape. The post-fix process exited normally, and eight existing safe-copy recovery tests passed. Three heap-cap tests, the ten-shader depth reflection test, three pool allocation tests and the recorder budget test also passed in 57184. Its integration fixture passed the image/buffer oracles, but that fixture requires `VICTORY_TEST_D3D_DEBUG`, not the host's `VICTORY_D3D12_DEBUG`. A separate debug execution (55479, retained in `issues/replay-debug-1130-0112.out`) confirmed the copy's 538 was gone and identified the remaining 1003 resource as `arguments`: its static clamp SRVs remained bound while the resource became writable. Rebinding those SRVs after the UAV transition was itself invalid (538 in session 97604), and clearing the root signature before that transition still emitted 1003 in 89727. The final fixture leaves arguments in SRV state after the clamp and transitions them to UAV only for the next writer, after binding the writer's root signature. It models COMMON after submission decay and SRV for the second write in the same list. Its byte/image checks now also reject every debug-layer note; this gate passed with `VICTORY_TEST_D3D_DEBUG=1` in session 84128.

The first eight seconds of the live diagnostic's native video have 480 canopy samples, all above the previous absence threshold: minimum green-minus-red -14.64, median -12.51, zero below -23. This agrees with the owner's stable-foliage observation; the diagnostic changes timing and cannot establish a production fix. The follow-up comparison with the mandy project was done against an external read-only checkout. Live validation and release measurements remain pending.

The experimental replay `--one-submit` path is now refused before device creation when the capture has multiple recorded submissions, and checked again when changing an already-loaded player's options. The player does not track the buffer promotions needed to replace their implicit state decay; a full wait or an enhanced global barrier does not reconstruct it. Normal replay retains the recorded boundaries. The synthetic fixture now verifies explicit rejection rather than executing the invalid merge. This is a correctness restriction, not a performance improvement or a general state-tracking implementation.

Mandy gate 97604 passed the three exact-float suites (22 forms, 26 input bit patterns, hardware and WARP, plus conservative fallbacks), nine RPC tests, three QueryApi/runtime tests and both relocation tests. The four-page XMem remap that failed before the production fix passed; the other existing XMem tests also passed. Its new rollback fixture initially used a replaceable placeholder-backed allocation and therefore did not actually force failure. It now uses an ordinary private reservation to exercise prefix rollback. CAS=1 passed all six synthetic LDS tests, while native unpaired atomics suspended WARP in both fixtures; hardware controls passed. The final CAS suite explicitly selects its translation with a test-only thread-local override, executes native hardware controls and CAS hardware/WARP, and requires identical native paired DXIL. Gate 89727 passed all six final CAS cases, all 29 XMem cases (one pre-existing ignored case), and five replay preflight cases. The native WARP failures remain recorded as failed controls; they were not silently skipped. Production shader switches remain off until measured.

`fixed-light1-1130-0147` ran the corrected quick-diag executable with D3D12 debug, light DRED, GPU timing and the protection census, but without the indirect probe or frame recorder. There was no crash, device loss or world freeze. IDs 538, 646, 1380 and 645 and the former POOL52 warning were absent from the full run log; the only D3D12 warnings were two pipeline-library cache misses (971). This is live validation of the four host corrections, not a visual flicker verdict. Native video capture stalled before producing a frame; its owned ffmpeg process was stopped after the game had ended. The helper now has a bounded timeout and a GDI capture fallback. The saved screenshot alone cannot establish temporal mesh stability.

That diagnostic measured 1,209 frames from 143 to 203 seconds: p50/p95/p99 **43.9 / 54.8 / 125.3 ms**, maximum 166.5 ms, or **22.8 FPS** at p50. System commit averaged 50,557 MB and available RAM 2,045 MB; paging averaged 3,833 input pages/s. Removing the recorder did not remove memory pressure or recover the release performance. The submit thread took 43.7 ms, including 13.3 ms of card-copy work and 18.2 ms of list steps. Instrumented GPU command time was 24.4 ms/frame; direct-list occupied time was about 26 ms, with about 0.67 ms in preludes. These values are diagnostics, not a comparable release regression or a 60 FPS result. A true release build with the same switches and scene is required next.

The repaired protection census now observes the previously missed placeholder classes, including 0x8404. The final samples include roughly 32–47 MB/frame sent in that class and no fetched bytes. They do not validate dropping copy-back work: protection changes and aliases remain incompletely tracked, and the census is not a proof that all GPU accesses obey the proposed class interpretation. No new read-only elision was enabled.

`fixed-rel1-1130-0202` is the true release profile without diagnostics, built after the host and Mandy correctness fixes. It kept PAIRED_LANES=1, SHADER_HOT=0, the three suspects and other pending performance flags off, frame generation off, and the same scene. Its nominal 90-second window selected 18 frame-time blocks containing 3,596 intervals and 90,209.1 ms: mean **39.8629 FPS**, p50/p95/p99 **23.1 / 39.3 / 44.8 ms** (43.3 FPS is the reciprocal of p50, not the mean), maximum 52.0 ms. No freeze or crash was logged. Available RAM averaged 6,243 MB, system commit 46,354 MB, paging 1,987 input pages/s, and GPU SM activity 94.7%. The debug run's roughly 23 FPS was not reproduced in release, but this is not a gain over the prior release baseline. Twenty seconds of GDI/NVENC recording are included in the window; its tail is not comparable to the prior run without video.

The new video is valid: 1904x1040, 970 encoded frames over 19.983 seconds, variable frame timing. The first eight seconds resampled at 60 Hz give 61/480 canopy observations below -23 (minimum -27.41, median -10.86). The native image at 1.433 seconds shows the canopy, bushes and the potted plant absent while their trunks/pot remain; other native frames show the vegetation present. Hair is present in that specific absent-canopy image. Thus the four host fixes did not resolve the visible defect, even though their D3D12 errors disappeared in the debug run. The resampled observations are not independent rendered frames or a general quality score. Evidence remains in the external run folder.

The new shader refusals were compared by identity: all 808 distinct failures in `fixed-light1` occur in the first 18,260 records of the append-only historical refusal file (2,325 distinct identities), the prefix loaded at the start of that run. None of those 808 occurs among the 17,560 distinct shaders translated successfully in `indirect-live1`. No translation regression by identity was found in that comparison; draw coverage still needs its own scene comparison. Calling these newly attempted failures new broken shaders would be incorrect.

An optional `PLACE_COPY_TRANSITION_ONLY` experiment now omits only the global barrier after `place_copy` returns COPY_DEST to COMMON. It keeps the earlier global and all resource state transitions; `place_source` is untouched. The transition's COPY-to-ALL scope already finishes the copy, including its source read, before later work. In session 43740, all three hardware/debug gates passed with the flag explicitly enabled: same-submission SRV consumers, copy/draw/copy/draw, and a new self-copy followed immediately by a real compute overwrite of the original range. The latter checks 1 MiB of preserved destination bytes and new source bytes with no intervening barrier in the self-copy case. The flag remains off pending A/B; the current scene has only about 24 eligible copies per frame, so no large gain is assumed.

### Indirect batch invalidation and divergent-loop regressions

The production `INDIRECT_BATCH=2` path retained an argument batch across a counted or multi-record clamp after a dispatch wrote new arguments. The individual clamp saw the new record, but a following simple dispatch could reuse the batch from before the write. Two hardware tests exercised the production batch/window/clamp selector and actual ExecuteIndirect calls: both failed before the fix in session 46264, with the source and middle dispatch at 7 but the final dispatch at 1. The D3D12 debug layer was clean, so API validation alone did not detect the stale-data defect. Code review also found that a resource-free direct draw did not terminate a batch marked as written, contrary to the batch boundary contract.

The selector was mechanically extracted into `State::indirect_arguments` so the tests consume its actual returned resource, offset and stride. An individual clamp now calls `synced()` before recording its wait/clamp, and every actual draw calls it through `drew()`. This discards only a batch marked as written; independent dispatches still share batches. In session 55046, counted, multi-record and direct-draw boundary tests all passed on hardware with the D3D12 debug layer required and no reported messages (0.25, 0.25 and 0.24 seconds). The direct-draw test records a real DrawInstanced and uses `drew()`, but does not cover `State::prepare/bind`. Live flicker attribution and performance after this correction remain pending.

Separate shader regressions exposed invalid local-wave certificates: a loaded VGPR compared with the first-lane index, a first-lane guard ORed with an extra lane, and a strict subset of the first-lane mask can change the total number of reservations between console wave64 and independent wave32 halves. The flat production selector still selected an exact form in those tests; the failed certificates alone do not identify the title's flicker.

The divergent-loop versions then reproduced a production-selected shader error in session 38764, before a convergence fix. Each logical lane performs lane-number-plus-one iterations. The canonical first-lane reservation should total 2,080, and the exact paired control did; the selected plain form returned 1,552 in every output lane. The extra-lane case returned 1,616 against the console/paired total 2,144. Forced-local output also differed between halves (1,584 versus 2,080 for the canonical case), consistent with an early post-loop read when barriers from different iterations meet. All four paired controls passed. These are synthetic execution failures, not measurements of which live title dispatch removes the foliage. Classification of a divergent loop's latch, the allocation proof and the preference for exact forms are under correction; reducing a barrier-cost threshold would not repair the underlying validity error.

`SHADER_HOT=32` now selects an off-by-default GUARDS experiment. It removes an intermediate select only when every use is eventually hidden by the same arm of a select with the identical SSA condition. Memory, wave operations, phis, branch/select conditions, integer division/remainders and unsafe conversions stop the proof. No operation is moved or duplicated, and final observable guards remain. Session 55046 passed all six tests selected by `guards_`, including the new bit-pattern equivalence, escaping-use, proof-budget and generated-program checks and two parser/structure checks. Hardware paired regressions, emitted-code comparisons and runtime performance are still pending. HOT is fixed for the process and cached translations/PSOs; changing its environment value is not a valid in-run A/B.

Session 46250 then ran the same five paired hardware regressions with GUARDS off and on, in separate processes from one test executable. All five passed in each mode, with no skipped hardware execution. These test durations are not performance benchmarks.

The convergence correction now puts a loop-closing branch in its own divergent region for every lowering, rather than only paired/pair-meeting modes. A plain form can no longer place an exchange there based on the false claim that all lanes revisit it. The local-wave verifier additionally requires a canonical MBCNT lane number and the complete first-lane reservation mask, but changes only its final verification pass; the previous dependency/effect veto remains. When paired is enabled and applicable, all existing exact plain forms are attempted before paired, with independent local halves deferred until both exact routes fail. The cost threshold stays at eight added barriers. No shader hash was added or special-cased.

In session 29543, all 13 local-wave regressions passed: five CPU checks and eight hardware counters, including all four divergent loops. The production selector now picks paired for those loops, and every output lane matches the console counter. The canonical forced-local case also executes correctly after its meetings move out of the divergent loop; the invalid guard variants are no longer certified. All 35 broader wave64 tests passed with HOT32, including the five paired regressions; three pre-existing unsupported wave64 controls returned without hardware execution, as before. Independent review found no static blocker. This fixes the reproduced synthetic errors; title flicker and frame time still require the next live release run. The verifier's other pre-existing approximation limits are not claimed to have been generally proved.

The new selection fixtures initially depended on the launcher's PAIRED_LANES=1 setting. Executing the existing test binary with all VICTORY_* variables removed reproduced three failures: the optional paired mode was off, so the existing approximate fallbacks produced loop totals 2,112/1,024/32 instead of 2,144/4,096/64. A test-only thread-local override now enables paired only around the production selector under test and restores the previous value by Drop. It changes no production default and uses no process-wide environment mutation. In session 27493, all 13 tests passed in a clean environment without the host feature or launcher flags.

### Release coverage and further live controls

The frozen release from `fixed-rel1` and the new release were compared on the same 533 input files and environment with the same DXIL validator. All 533 emitted and validated in both, with no final loss. The 22 changed DXILs were exactly the programs moving to paired: seven formerly local, four plain and eleven plain retries. The other 511 DXIL hashes were identical. Static barrier calls fell from 1,473 to 1,414; total DXIL grew from 25,032,792 to 25,742,780 bytes. This is translation coverage, not full execution equivalence. Complete per-program provenance remains outside Git under `profile/wave-baseline174-1130-before` and `profile/wave533-1130-after`.

On the same new release, the eight selected expensive programs all validated with HOT0 and HOT32 (16/16, no pipelines or dispatches). GUARDS removed 2,285 selects and 3,628 bitcasts: 101,738 to 95,825 IR nodes in total. The HairOnly pass went from 46,499 to 41,898 nodes; its embedded name identifies shadow-mask generation, not hair geometry generation. Wave operations, phis, handles, blocks and all 14 memory fences were unchanged; no group barrier exists in these eight programs. Seven DXILs changed, with the vertex shader identical. Driver optimization may already eliminate bitcasts, so no frame-time gain follows from these counts. Evidence is in `profile/guards-offline-1130/run-current`.

`wave-fixed1-1130-0250` ran the new true release with HOT0, the three original suspects off, BATCH2 and frame generation off. Its nominal 90-second window selected 18 blocks containing 3,482 intervals and 90,243.8 ms: mean **38.5844 FPS**, p50/p95/p99 23.8/39.7/44.3 ms, maximum 66.0 ms; 42.0 FPS is the reciprocal of p50, not the mean. The world began at 103 seconds and the measurement covered 130-220 seconds, so its warmup differs from the earlier release control. There was no freeze, crash or device loss. Median draws/frame were 4,382, available RAM averaged 6,062 MB, commit 46,311 MB and GPU SM activity 94.8%. This is not a demonstrated speed gain.

The same run's video confirms that the visual defect remains. Its first eight seconds contain 41/480 resampled canopy observations below -23. The exact resampled image at n=466 (7.7667 seconds) shows hair, palm geometry, bushes and the potted plant absent together. A normal frame shows them present. Accurate extraction must use the same fps=60 filter and sample number as the score: seeking directly to the rounded timestamp in the variable-rate video can select the following good frame instead.

`wave-batch1-1130-0256` changed only INDIRECT_BATCH to 1 in the same executable. Ending the batch at every dispatch did not solve the defect: the exact n=119 image and the four-second image still show missing hair and vegetation/partial palm geometry. There were 96/480 canopy observations below the same scene-specific threshold. Its nominal 90-second window selected 18 blocks containing 2,578 intervals and 90,413.5 ms: mean **28.5134 FPS**, p50/p95/p99 27.7/55.4/72.6 ms, maximum 183.4 ms (36.1 FPS is the reciprocal of p50), with no recorded freeze/crash. Its world began at 36 seconds and its window was 112-202 seconds; median draws/frame were 4,645, commit 48,427 MB and available RAM 5,006 MB. This remains a diagnostic control, not a default change or a solution. Resampled observations are not independent rendered frames.

Review of the earlier bounded probe found a coverage gap: it retained 256 of 30,048 matching calls, the first 32 per frame. All 44 observed programs with Hair/Tree/Foliage/Grass/Prop names were outside those samples, including the named foliage mesh consumers. The one raw/clamped difference belonged to a weathering draw, not an identified hair/foliage consumer, and did not contain the clamp's actual input. The release logs also lack per-shader bindings. Named consumers and producer candidates were mapped externally for the targeted probe below; a recording-frame label alone cannot identify the image actually presented.

### Exact interval means and targeted present/argument evidence

The mean frame rate is `1000 * number_of_intervals / sum(interval_ms)`. The configured window is read from each run's `window` file as Unix bounds `a <= block_timestamp < b`; every selected `frame times, ms` block contributes all its logged intervals. Dividing their count by the nominal 60 or 90 seconds is incorrect when the selected blocks cover a different duration. This selection does not clip individual frame intervals at the wall-clock boundaries. The reciprocal of p50 is also not the mean. The first five recalculations, source-log hashes and exact per-block receipts are in `<data dir>\issues\fps-interval-means-1130.json`; the separate HOT0 receipt is `<data dir>\issues\fps-hot0-interval-1130.json`. The later EARLY_SIGNAL pair, executable hashes, decimal interval sums and per-block means are recorded separately in `<data dir>\issues\fps-early-signal-flicker-audit-1130.json`, generated by the sibling `fps_early_signal_flicker_audit_1130.py`; the calculator checks each interval count against the run's report and requires identical retained executables.

| Run | Unix window, start inclusive / end exclusive | Blocks | Intervals | Sum, ms | Mean ms/frame | Mean FPS |
|---|---|---:|---:|---:|---:|---:|
| fixed-rel1-1130-0202 | 1796015051 / 1796015141 | 18 | 3,596 | 90,209.1 | 25.0860 | 39.8629 |
| wave-fixed1-1130-0250 | 1796017953 / 1796018043 | 18 | 3,482 | 90,243.8 | 25.9172 | 38.5844 |
| wave-batch1-1130-0256 | 1796018303 / 1796018393 | 18 | 2,578 | 90,413.5 | 35.0712 | 28.5134 |
| target-mesh2-1130-0332 | 1796020502 / 1796020562 | 11 | 2,129 | 55,691.2 | 26.1584 | 38.2287 |
| target-learned0-1130-0341 | 1796021020 / 1796021080 | 12 | 2,336 | 60,773.3 | 26.0160 | 38.4379 |
| target-hot0-1130-1130-0349 | 1796021534 / 1796021594 | 12 | 2,299 | 60,882.4 | 26.4821 | 37.7613 |
| target-early0-1130-1130-0404 | 1796022412 / 1796022472 | 12 | 2,148 | 60,887.5 | 28.3461 | 35.2782 |
| target-early1-repeat-1130-1130-0412 | 1796022936 / 1796022996 | 12 | 2,256 | 60,875.8 | 26.9840 | 37.0591 |

The three targeted runs used one release executable built with `diagnostics`, D3D12 debug and GPU timing off, no full recorder/PNG capture, frame generation off and SHADER_HOT=0. They are release measurements with instrumentation and native video, not pure-release controls. The targeted configuration used nine external shader filters, 24 recording-frame labels, a 256-sample total cap, 12 samples per label and two records per indirect call. At most the first operation of each PSO per recording-frame label is selected. Direct Dispatch and DispatchMesh events share the budget and report emitted CPU group counts without extra readback. Indirect snapshots still copy the GPU source/count and executed scratch immediately before consumption, retain resources until reset and Map only after the latest submission's fence.

With the probe enabled, an immutable glyph atlas writes the present job's `Shown.frame` onto its backbuffer. Boundaries log that present's fence and the preceding present fence. The analyser matches the COM identity of the Host retirement fence and `previous_present_fence < sample.fence <= present_fence`; this is submission order in the retirement domain, not proof of pixel causality or display-completion time. Reused recordings, ambiguous replays and missing/overlapping boundaries remain unassigned. There are at most 52 present boundaries in these runs and two reports per selected recording; source COM/offsets and truncation are explicit. The frame-label decoder retains unconfident labels as missing, and resampled video rows are never counted as independent game frames.

`target-mesh2-1130-0332` kept COMPARE_HOT=1 and DECLARE_LEARNED=1. It captured **199 reports: 80 direct and 119 indirect**, from 2,448 matching calls; 2,249 calls were outside the sampling quota. Eight of nine filters and ten PSOs were observed. Every report had a unique retirement interval, with no reuse, replay ambiguity, invalid-under-guard arguments or truncated records. All 119 indirects were single-record mesh commands without a count buffer; raw and executed bytes agreed. The 43 zero-group samples were not count-zero: 39 belonged to two PSOs that were always zero in the sample, and four were transient zeros of otherwise nonzero PSOs. HairVB and HairIB dispatch groups stayed at 127 and 323; PropNoCull stayed at 117. TreeCull's first sampled dispatch varied between 8 and 190 groups; it had about twelve matching calls per frame, so those changes need not describe the same logical batch.

The baseline's arguments cover present intervals **6393-6417**. Three transient zero samples (28-30) belong to interval 6396, and sample 37 to 6397; raw source and executed arguments were already zero together. Manual native-image inspection found palms and the potted plant present at FRAME6396, and missing left/background tree/palm geometry at FRAME6397 while the central palm and pot remained. Thus a zero of the first sampled call is not a general mesh-loss detector. The confirmed missing-vegetation image at **FRAME6425**, resampled n335/n336, is outside the argument window. Hair remains in that image. The earlier right-hand colour ROI reported zero of 480 samples below -23 because a passing truck contaminated it; that was a false clean result, not evidence of stable foliage.

A central palm ROI at `(900,170,100,100)`, using the fraction of pixels with luma below 50, separates the baseline's manually inspected FRAME6425: its fraction is zero. The full twenty-second baseline video has repeated zero/near-zero central-ROI observations, including n335/336, n668-670, n751/752 and n823. These remain a scene-specific proxy; image inspection determines what disappeared. Native frame IDs were checked against the decoder, including FRAME6231 with vegetation present, FRAME6425 without it and FRAME6495 with it present again. Full per-PSO identities, arguments, video labels and images remain outside Git in the run folder.

`target-learned0-1130-0341` disabled DECLARE_LEARNED while keeping COMPARE_HOT=1. It captured **202 reports: 86 direct and 116 indirect**, from 2,325 matching calls; 2,123 calls were outside quota. Seven of nine filters and nine PSOs were observed. All reports associated uniquely, raw/executed arguments agreed, and there were no invalid/truncated samples or reused/ambiguous recordings. Twenty-three of its 24 zero-group samples belonged to one always-zero PSO. The only transient zero, sample 175 at present interval **6488** (video n310/n311), belonged to the mesh family normally dispatching one group. Native inspection of n97, n310 and n392 found hair, palms and the potted plant present, including FRAME6488. The full twenty-second central-ROI scan had 1,200 resampled observations, a minimum dark fraction of 0.6572 and no disappearance-like drop.

This contrast does not establish that learned declarations cause the defect or that disabling them is sufficient. The first-operation samples and scene content differed: one baseline PSO contributing 19 stable zeros had no match in the control, PropNoCull changed from 117 to 104 groups, and TreeCull included 180 rather than 189/190 groups. The drop from 43 to 24 zero samples is therefore not a repair metric. The measured mean difference was only -0.1424 ms/frame (+0.2093 FPS), within the separate-run noise bar. Sampling of GPU arguments also does not prove that GPU outputs became coherent with title CPU memory before a signalled fence.

`target-hot0-1130-1130-0349` then disabled **COMPARE_HOT**; this is distinct from SHADER_HOT, which remained zero throughout. It completed without a crash/device loss and measured p50/p95/p99 **25.6/33.8/40.8 ms**, maximum 68.9 ms, with the **37.7613 FPS mean** above. Its probe produced **228 reports: 84 direct and 144 indirect**, all associated, with 48 zero-group samples and no raw/executed difference. Both inspected visual failures are outside its 24-frame argument window: n71, **FRAME6192** at 1.1833 seconds, lacks palms, bushes and the potted plant while hair remains; n1034, **FRAME6759** at 17.2333 seconds, has partial/square foliage with the pot and hair present. Their central dark fractions are 0 and 0.1004, while the remaining observations have a minimum around 0.623. This control rules out claiming a general visual fix from the clean twenty seconds of LEARNED=0. No launch default or 60 FPS claim follows from these runs.

### Cold-piece comparison and publication after a real fence

The synthetic hardware regression `host::upcheck::tests::cold_piece_is_visible_when_its_queue_fence_completes` reproduced a separate correctness defect in COMPARE_HOT. It creates a 4 MiB carded buffer with its comparison twin, lets the previous hot/sent windows expire by advancing 300 test frames, and makes two integral write declarations in the same frame. The first keeps a word zero; the second writes `0xa5b6c7d8` on the GPU. It uses the real `execute_own`, `late_signal` and title fence, then saves the title word immediately after observing fence completion, before any further submission, readback or settle. An auxiliary readback afterwards independently checks that the GPU performed the second write. EARLY_SIGNAL, DECLARE_LEARNED, DECLARE_BOUND, DECLARE_PAGES, MARKS, PLACED_BEHIND, PICKED_WRITES and UPCOPY_CHECK are zero in both processes; relay mode 2, relay copy, hardware and D3D12 debug are required. The test verifies the effective HOT value before and after the sequence, including an A/B override.

The **before-fix gate, session 5657**, passed with HOT0 in 0.38 seconds: the title held `0xa5b6c7d8`. HOT1 failed in 0.23 seconds: the title still held zero after the fence, although the auxiliary GPU readback held the new word. Both reported `queued_signal=true` at frame 300. The failure is at the final title-memory assertion, after the GPU-content assertion. This proves stale publication for the synthetic sequence; it does not identify a particular missing mesh in the game.

The correction removes comparison deferral by frame, including LEFT/owed, the sent/looked/left state and the upload-hash filter associated with deferred pieces. `card_before` includes every declared span, preserving its existing compare/fetch ordering and the fallback when a twin or difference-buffer capacity is unavailable. The legacy COMPARE_HOT option now requests tracking for the experimental learned-declaration history and census; it never omits a comparison. Naming it in A/B still retains that history in both phases, and DECLARE_LEARNED's existing dependency on `named()` is preserved. This does not repair the independent EARLY_SIGNAL contract or establish that learned declarations are safe.

The correction was applied **after** the two EARLY_SIGNAL live controls below. The **after-fix gate, session 71082**, passed HOT0 in 0.30 seconds and HOT1 in 0.26 seconds, both with the new title word after the real fence and the matching GPU word. The callback collector uses `ID3D12InfoQueue1` with IGNORE_FILTERS, so the relay draining InfoQueue cannot hide an error; it unregisters before inspecting its independent notes. No ERROR or CORRUPTION was recorded. Warning **1424**, a queue Wait for the always-satisfied fence value zero, appeared in the before-fix HOT0 run and in both after-fix runs; these are not warning-free gates. Evidence is in `<data dir>\issues\gates-hot-publication1-hot{0,1}.{out,err}` and `gates-hot-publication2-hot{0,1}.{out,err}`.

### EARLY_SIGNAL control and repeat with the same executable

The next controls both used the retained release-with-diagnostics executable with SHA-256 `586d46b54abea0d7b3a918884649e4d806044f0b42e1dd65aa7a5ddcf74d7c3e`, before the HOT production correction. COMPARE_HOT and DECLARE_LEARNED were zero, frame generation stayed off, and shader/draw coverage was preserved. The comparison changed EARLY_SIGNAL from 0 back to 1 in separate processes. Each nominal measurement window was 60 seconds, with a forty-second native GDI video. Both completed without a crash.

`target-early0-1130-1130-0404` measured **35.2782 mean FPS** from 2,148 intervals totalling 60,887.5 ms, with p50/p95/p99 **27.3/41.4/48.5 ms** and maximum 205.8 ms. Its forty-second central-palm scan contains 2,400 resampled observations, minimum dark fraction **0.6481**, and no observation below 0.2. Native inspection confirmed hair, palms, bushes and the potted plant present at FRAME6094 and FRAME7364. This is a clean observed window under the scene-specific check, not a guarantee for all scenes or all rendering paths.

`target-early1-repeat-1130-1130-0412` measured **37.0591 mean FPS** from 2,256 intervals totalling 60,875.8 ms, with p50/p95/p99 **26.4/32.5/41.7 ms** and maximum 73.6 ms. The repeated control reproduced the missing vegetation: n630/n631 at **FRAME6552** (10.50 seconds) have central dark fraction zero; n1531/n1532 at **FRAME7091** (25.5167 seconds) have fraction 0.0003. Native images confirm missing palms, bushes and the plant in the pot while hair remains. Vegetation is present again at **FRAME7092**, n1533. These are four resampled observations of two missing-vegetation frame labels, not four independent rendered failures. The native checks are retained as `repeat-check-02.png`, `repeat-check-04.png` and `repeat-check-05.png` in the run folder.

The repeat's targeted probe produced **208 reports: 88 direct and 120 indirect**, with no zero arguments in its sampled window. The visually bad frames are outside its 24-frame argument window. Consequently, those samples cannot distinguish culling/output loss from a later alpha or resource-coherence problem. The old `frame-label-summary.json` absence field is not the central-palm metric and must not override these native confirmations; the central scores are in each run's `central-palm-full-scores.csv`.

In this sequential pair, EARLY_SIGNAL0 cost **+1.3622 ms per interval / -1.7809 mean FPS** relative to the repeat with EARLY_SIGNAL1. The code's early-signal contract publishes title fences when prior submissions have been sent rather than when their GPU work and copy-back have landed. The repeated visual contrast supports investigating that synchronization/publication contract. Separate processes and changing scene/job data still prevent a universal causal or visual-cure claim, and neither run approaches 60 FPS.

After these controls and the HOT regression fix, the launch defaults were made conservative in all three entry points: `Play-VIctory.cmd`, `apps/victory/src/play.rs` and `scripts/play-foxhound.ps1` now set COMPARE_HOT=0, DECLARE_LEARNED=0 and EARLY_SIGNAL=0 unless overridden. COMPARE_HOT's description reflects its remaining tracking role. The next acceptance step is a pure release performance run and longer visual validation with full shader coverage and frame generation off.

### Pure release: residual foliage loss and a control without video

Build session 1590 produced a pure release, without `diagnostics`, with the HOT publication correction and the three conservative launcher defaults. Its SHA-256 is `100d0cfd71a6c340744302e7afe44a2a73f7058befeec0e9f42415384206a708` (15,480,832 bytes). Both controls below copied this exact executable, restored the benchmark save and retained the existing rendering settings. Frame generation, SHADER_HOT, MARKS, PLACED_BEHIND, DECLARE_PAGES and the six agent experiments were off. COMPARE_HOT, DECLARE_LEARNED and EARLY_SIGNAL were explicitly zero. AT=180, WORLD_SETTLE=24 and MEASURE=90 were the same in both processes. Neither crashed or reported a freeze.

| Run | Native video | Logged intervals | Sum of intervals (ms) | Mean ms | Mean FPS | p50 / p95 / p99 (ms) |
| --- | --- | ---: | ---: | ---: | ---: | --- |
| ordered-base-1130-1130-0427 | 60 s | 2,967 | 90,319.2 | 30.4413 | 32.8502 | 27.9 / 50.7 / 58.5 |
| ordered-novideo-1130-1130-0445 | none | 3,392 | 90,248.4 | 26.6063 | 37.5852 | 24.5 / 43.0 / 49.1 |

The first run's sixty-second central-palm scan contains 3,600 resampled observations. The minimum is **n1543 at 25.7167 s, dark fraction 0.0767**; the other observations are at least 0.7268. Native images at n1542/n1543/n1544 confirm one missing-foliage observation between intact images: palm crowns, bushes and the plant in the pot disappear or become incomplete, while the pot, car and hair remain. Images at n0 and n3599 also retain hair and vegetation. This pure release has no FRAME marker, so n1543 is a video sample index, not an independently identified present/frame. The proxy is specific to this camera and lighting; selected native images are not exhaustive proof about hair or every rendering path. Evidence is in `central-palm-full-scores.csv` and `ordered-check-01.png` through `ordered-check-05.png` beside the external video. **EARLY_SIGNAL=0 is therefore not a general visual cure.** It remains the conservative publication setting; the earlier forty-second clean window and the contrast with EARLY_SIGNAL=1 do not isolate the residual cause.

The video interval was +4.932 through +65.645 seconds of the ninety-second measurement window, 67.46% of it. The raw interval means select complete log blocks by the exact Unix windows, respectively `1796023855 <= t < 1796023945` and `1796024926 <= t < 1796025016`, and use `1000*N/sum(ms)`. The no-video control used the existing `fps-measure.sh` path directly through the ignored helper's FPS_VIDEO=0 option; it retained the executable freshness check, fixed runner path, save restore, counters and screenshot after measurement. The observed difference is -3.8350 ms/+4.7350 FPS, but this is a serial pair, with changing scene/streaming state and the video helper's temporary topmost setting, not an isolated causal cost of encoding.

All 87 memory samples of each run are inside its measurement window. With video, system-wide Pages Input/sec averaged 3,522.44, available memory 4,516.82 MiB and committed memory 47,352.66 MiB (46.243 GiB). Without video these were 759.45, 6,630.41 MiB and 45,946.02 MiB (44.869 GiB). These are whole-system counters, and Pages Input is not exclusively pagefile activity. The video run concentrated 21,626.98 Pages Input/sec in its first ten seconds and 1,689.07 afterwards; these are not boot samples. GPU SM utilization averaged about 95% in both. Encoder-active samples used a memory clock of 10,251 MHz; the no-video run had encoder zero and 10,501 MHz throughout. The counter differences reinforce the need to separate visual recording from performance acceptance, without subtracting an estimated recorder cost from FPS. Exact blocks, hashes and counters are retained in `issues/fps-ordered-base-1130-audit.json` and `issues/fps-ordered-novideo-1130-audit.json` outside Git.

### GUARDS cold start and the derivative proof boundary

`ordered-guards-1130-1130-0436` changed SHADER_HOT to 32 on that same executable, but PRELOAD=0 left the new translation/pipeline variant cold. It spent roughly 150 seconds at one draw per frame, then entered the world while recording threads waited for host compute pipelines. One stall exceeded sixteen seconds before a title-side null-write exception ended the process at about 202 seconds. Session 99201 returned 1 before a measurement window or video was created. This is **not a valid FPS result**, and no device removal is recorded. The launcher already documents that null-write signature in connection with slow cold pipeline creation. A prepared-cache repeat is needed; the failure alone does not establish a shader-result regression.

A separate review found that GUARDS accepted the entire `dx.op.unary` ReadNone family, although DXIL derivative opcodes 83-86 read neighbouring lanes. No current production emitter caller was found using those derivative opcodes; its quad operations already escape the proof. Nevertheless, a four-lane IR oracle reproduced the generic bug: preserving the neighbour values gives 190/290 in the one observed lane, whereas removing the intermediate select gives 10/20. Before the fix, session 91552 passed six related tests and failed the new test with all four wrong results. The correction requires a known lane-local family, constant i32 opcode and matching arity. Session 69375 then passed all seven selected tests in 0.02 seconds. This fixes the proof boundary, not the title crash or the residual foliage defect. SHADER_HOT remains off by default, and 60 real FPS has not been reached.

### Mesh READFIRSTLANE: a reproduced wave-width mismatch

The constructed 128-thread mesh test reached the RTX 4070 SUPER (10de:2783, physical wave range 32..32) in `gates-mesh-firstlane-before3`, session 11884. Flat thread IDs, independent console-wave bases, write markers and surrounding sentinels all matched. The sole failure was READFIRSTLANE: the four physical waves returned 0, 32, 64 and 96, each repeated 32 times, instead of console-wave bases 0 and 64, each repeated 64 times. The test took 0.18 seconds and the required D3D12 debug layer reported no warnings or errors. Two earlier attempts had fixture setup defects (user-data root indexing, then an ignored initial state on a DEFAULT buffer); those were corrected before calling this a translator failure.

This is a concrete translation defect, but its relationship to the live foliage or hair loss remains unproven. Static inspection found common preamble reads in the five targeted mesh consumers, as well as partial-EXEC descriptor-selection loops that cannot safely receive group barriers. The opt-in correction, `VICTORY_MESH_FIRSTLANE=1`, is limited to full-EXEC reads proven to be reached by the entire group without an intervening return or loop, and with no later reentry. It preserves the title's LDS range and indices; one private dword per thread follows the title's allocation, within the mesh limit of 28 KiB. Reads already proved uniform and groups of at most 32 threads retain the previous path. The switch is process-fixed, participates in the translation-cache key and remains off by default.

After static review, session 46093 passed all four CPU checks: the common-path proof, scratch bounds, preservation of both synchronization barriers per exchange through cleanup, and identical translated/validated DXIL for an excluded partial-EXEC read. The hardware test was then run separately, on the same NVIDIA adapter, with the option enabled: session 80411 passed in 0.22 seconds, including all 128 broadcast values, controls, sentinels, a 512-byte PSV0 scratch declaration and clean debug messages. Disabling the option in the same test binary reproduced the original 0/32/64/96 broadcast in session 94171 (expected failure, 0.19 seconds). After excluding descriptor-waterfall reads from scratch reservation, session 2982 repeated the four CPU checks and the hardware gate; both passed, with the NVIDIA test taking 0.19 seconds. These gates establish the constructed defect and its limited fix; a live visual repeat is still required, and no game-flicker cure or frame-time gain is claimed.

The frozen release diagnostics executable was compared with MESH_FIRSTLANE off and on against all 1,138 distinct captured mesh inputs in `profile/mesh-coverage-1130/experiments/mesh-prefix1`, session 56135. In each arm, 1,128 programs validated and the same ten failed final DXIL validation. There were no coverage regressions or improvements, and the five targeted consumers validated in both arms. The validator binary was identical; input/output/primitive signatures and every PSV0 byte outside the shared-memory size agreed. The differential coverage/interface gate passed, while each individual translation arm correctly returned failure for its ten refusals. The enabled arm changed 1,075 DXIL programs, increasing total output from 24,519,435 to 24,758,231 bytes and the static barrier count from zero to 7,096. Those static totals do not measure GPU cost. Five constructed CPU tests of the external comparison helper passed in session 13318, including rejection of missing targets, changed interfaces and modified artifacts. Full manifests, validator diagnostics, DXIL and hashes remain outside Git.

The ten pre-existing validation failures split into five mixed interpolation-mode rows and five vertex-plus-primitive outputs over 32,768 bytes. Their final validator diagnostics and stderr are identical across arms; none is a targeted consumer. Their DXIL is not identical: the correction adds 512 bytes of scratch and four or six static barriers, while preserving signatures and the rest of PSV0. These remain real validation gaps; this audit does not establish that they are benign or responsible for the observed flicker.

The longer argument trace passed all eleven CPU tests in session 11884. Its frame/sample limits are now 4096/32768, with disjoint slots in one lazy readback allocation per engine and no reuse of a slot after landing or reset. At two records per sample each engine's allocation is 2.625 MiB; the configured maximum of sixteen records is 20.125 MiB per engine. These figures exclude metadata and log memory. The native-video helper keeps the FRAME marker and requests 120 seconds, but samples may end before the video when a quota fills; the uncovered tail must remain unassociated. This path has not yet been validated in a live run.

### CARD_COMPARE final combine: correct but not worth retaining

The final-combine unroll candidate passed the full hash/output oracle on both the RTX 4070 SUPER and WARP, for both span and run layouts, all three modes, three boundary/skew cases and nine update phases. `gates-card-compare-unroll1` in session 11884 executed the release test in 0.94 seconds. A separate release process, with the debug layer off and other host work paused, repeated hardware correctness and measured eight alternating GPU-timestamp pairs for each of twelve workloads (`gates-card-compare-cost1`, session 93704, 1.68 seconds). Upload, recording, submission, fence waits and CPU readback were outside each timed interval; the resources were initialized DEFAULT allocations.

The median differences were -0.512 to +206.848 microseconds per entire timed batch for the span layout, and 0 to +3.584 microseconds for the run layout. Most batches contained eighty rounds; these are not per-frame savings. No workload showed a relevant gain. The runtime selector, its switch and its dedicated fixture were removed, preserving the existing production compare shaders. The reproducible patches, fixture and receipts remain outside Git under `<data dir>\patches\card-compare-unroll-1130` and `<data dir>\issues`. This experiment does not justify another game run or a performance claim.

### Workspace gates before the next mesh run

`workspace-1130-mesh4`, session 66846, passed all four required gates: default and all-feature Clippy with warnings denied, `cargo test --workspace --locked`, and asset policy (415 files). The GPU unit suite reported 873 passed and 47 ignored; the shader suite reported 412 passed and five ignored. Opt-in hardware checks described above were run separately. The full commands, timestamps, exit codes and logs are retained in `<data dir>\issues\workspace-1130-mesh4-results.json` and its sibling files.

Closing these gates required registering the new diagnostic IDs, deleting the retired pool warning's unused registry entry, mechanical extraction of existing tests/helpers to respect the Rust file-size cap, and local Clippy fixes. Two pre-existing early-depth tests also had stale fixtures: `0x1450` contains a memory-execution bit and therefore uses the compulsory early-test path, whereas the tests expected the optional path. The two focused tests failed before the correction (session 44352) and passed afterwards (session 42644). They now cover the optional on/off path, each memory-execution bit and both together with the switch on and off, the correct diagnostic buckets, and validation of all nine emitted DXIL results when the validator is available. Production early-depth behavior was unchanged. The next live run still has to establish the mesh correction's effect on image stability and GPU time.

### Mesh correction enabled: first list profile

`mesh-first-lists-1130-1130-0559`, session 16518, ran the new release diagnostics build with MESH_FIRSTLANE=1, SHADER_HOT=0, COMPARE_HOT=0, DECLARE_LEARNED=0 and EARLY_SIGNAL=0, without video or frame generation. The full preload processed 185,478 registered pipeline records in 878 seconds; its log and receipt were copied into the run folder. The run completed without a crash or freeze. In window `1796030238 <= t < 1796030298`, eleven selected blocks contained 1,965 intervals totalling 55,814.1 ms: 28.4041 ms mean, 35.2062 mean FPS, and 27.6/36.3/45.1 ms p50/p95/p99. The saved image has hair, palms, hedges and the potted plant present; a single image cannot settle intermittent loss.

The direct queue's weighted union of stamped lists and preludes was 23.2528 ms per frame: 22.6567 ms of lists and 0.5971 ms of preludes, about 81.86 percent of the measured span. There was no compute-queue block in the window. The longest individual list was 3.58 ms. Two list families alternated as the longest, but the printed pipeline names are members of each list rather than exclusive attribution. The next useful performance recut is per-command lite timing. This is an instrumented result: list timing also disables RECORD_BEHIND and SENDS_BEHIND, so these frame times do not isolate the mesh correction's cost or replace a plain-release acceptance run.

Every block of the separate pass/wait ring reported lost stamps: 3,947 pairs in total, between 244 and 525 per block. This ring is distinct from the per-HostList timestamp heaps. Its retained pairs showed compare at 1.5196 ms/frame, hash at 0.0500 and ambient categories totalling about 0.3308; they are incomplete bounds that can include preceding or overlapping work and must not be extrapolated or added to the list union. None of the ten offline mesh validation failures was explicitly named in this run's game/preload logs; aggregated refusals lack enough identity to rule out participation. Their available names did not identify the five targeted foliage consumers.

### Mesh correction enabled: residual foliage loss in the long video

`mesh-first-long-1130-1130-0629`, session 16137, used the same executable and translation settings as the completed list profile, reusing its verified preload with PRELOAD=0. It completed with no crash or device removal. Its single 332 ms world freeze was at 09:30:49 UTC, during heap-view/list preparation, about 126 seconds before the measurement window. The 150-second window reported p50/p95/p99 of 28.2/42.6/49.5 ms over 5,239 intervals; video and the argument probe were active, so this is not plain-release FPS acceptance.

The video is 120.000 seconds at the native 1904x1040 client size, with 6,431 encoded frames. Resampling to 60 Hz yields 7,200 observations: all FRAME labels decoded confidently, representing 3,841 distinct presents from 7169 through 11224, with no decreasing IDs. These observations do not cover every game present. A fixed dark-pixel threshold saturated as the scene became night. A Sobel/temporal-median proxy over palms, hedge and potted plant was therefore calibrated against the known bad observation 1543 in `ordered-base`; that existing loss was the strongest event in the calibration interval, with stable sky/pavement controls.

The new video has a visually confirmed loss at observation 6770, 112.833 seconds, FRAME 10991. Native images show normal vegetation at FRAME 10990, simultaneous disappearance of the palms, hedge and plant at 10991, and return at 10992. Hair, character, car and ceramic pot remain. The labels were also read manually; the first and last video images retain vegetation. The strongest structural drop was 64.4 percent with stable controls. This establishes at least one residual occurrence with MESH_FIRSTLANE enabled; the correction fixes the constructed wave-width defect but does not cure this game flicker. Lesser metric candidates were not all classified manually.

The bounded trace completed without parse errors, readback misses, failed allocation, ambiguous replay or recording reuse. All 32,768 reports joined a unique retirement interval: 20,504 indirect and 12,264 direct. There were no sampled raw/final argument differences or invalid guarded arguments. Its 4,788 zero samples were mesh dispatches with [0,1,1], executed count one and raw equal to final; one sampled mesh/pixel pair was always empty. These selected zeros do not establish pixel causality. Sampling covered 3,468 presents from 7331 through 10801; 3,281 appear in the video between 4.750 and 107.217 seconds. The confirmed bad FRAME 10991 lies beyond the sample quota, so it has no captured arguments. A repeat focused on the mesh consumers can preserve the bounded allocation while extending coverage through the video. Full trace, metrics, calibration and native images remain outside Git in the run folders.

### Per-command GPU profile before testing GUARDS

`mesh-first-lite-1130-1130-0644`, session 86918, completed without a crash or freeze using the same release diagnostics executable, MESH_FIRSTLANE=1 and SHADER_HOT=0, with lite/list timing and no video or trace. Its existing preload was verified and reused. The twelve complete log blocks selected by `1796032041 <= timestamp < 1796032101` contain 2,088 intervals totalling 60,918.0 ms: 29.175287 ms mean and 34.275584 FPS. These are complete blocks selected by their logging timestamp, not individually localized presents within exactly sixty seconds. The p50/p95/p99 were 28.6/36.7/44.7 ms. Every selected timing denominator agrees with its block's interval count.

Weighted per-command timing is 21.731992 ms/frame. Dispatch contributes 9.84650 ms in 1,301.11 calls/frame, indirect 9.82984 ms in 4,316.68, and direct mesh 0.98194 ms in 757.34. The direct queue's independent list union is 23.839411 ms/frame, including 0.602926 ms of preludes. These measurements overlap and must not be added. The own-pass ring again lost timestamps (2,963 across the twelve blocks); its compare 1.56159 ms/frame and hash 0.05329 remain incomplete inclusive bounds. The top40 rows cover only about 56.8 percent of the total command timing, and a missing row is not a zero-cost program.

The generation of hair shadow masks is the largest individual command in all twelve blocks: 2.24431 ms/frame in one call/frame, with block means 2.20-2.32 ms. The next compute-indirect command is 1.41923 ms/frame; a draw-indirect and another compute-indirect are 0.85169 and 0.84876. Tree-batch culling contributes 0.54834 ms across approximately twelve calls/frame. The denoise and decal programs named among the first members of the earlier long lists do not appear in these top40 rows. The profile therefore supports a controlled GUARDS32 test against the measured shadow-mask program: the prior offline reduction removes selects/bitcasts there, while its waves, memory operations and barriers remain unchanged. The driver/GPU benefit is still unmeasured. External `lite-summary` retains weighted blocks, raw source lines, ranking, parser warnings and an independent aggregation audit. This diagnostic run is not final plain-release FPS acceptance; 60 real FPS remains unmet.

### A missing-vegetation present inside the active mesh probe

`mesh-only-long-1130-1130-0652`, session 69875, repeated the same executable and translation settings with only the five mesh filters. It completed without crash, device loss or a reported freeze. Its thirty selected frame-time blocks contain 5,309 intervals totalling 152,265.1 ms: 28.680561 ms mean, 34.866821 FPS and 27.9/41.8/48.2 ms p50/p95/p99. These complete blocks include the native video and argument probe, so they are not pure-release performance acceptance.

The 120.000-second video contains 6,145 encoded frames and 7,200 observations after 60 Hz resampling. All labels decoded confidently, representing 3,777 distinct presents from 7038 to 11156. The trace started at recording label 7192, approximately 5.56 seconds after recording began, and ended at the exclusive label 11288, approximately 3.09 seconds after the video ended. Six PSOs were active. It used 24,151 of 32,768 sample slots and ended because of its 4,096-frame limit, with no allocation failure or readback miss. All 24,151 indirect reports joined unique retirement intervals; no replay ambiguity, raw/final difference, invalid guarded argument or truncation was reported. Among video labels, 3,559 distinct presents have selected samples. The initial interval and other unsampled presents remain gaps.

Native images confirm the broad vegetation loss at FRAME 9710 (observations 4702/4703, starting at 78.3667 seconds). Palms, bushes and the plants in the pot disappear while the character, hair, car and ceramic pot remain. FRAME 9709 immediately before and 9711 after contain the vegetation; their labels were read manually. Only those two repeated observations exceed 0.3 in this video's calibrated joint structure metric. Secondary reviewed candidates were ordinary occlusion by the character's arms or a vehicle. The video does not observe every game present, so this establishes at least one failure, not a count of all possible failures.

This occurrence is inside the active probe. Six selected PSOs have exactly the same raw and executed arguments in 9709 and 9710, with executed count one and one complete sampled record each. Their two zero-X operations are also zero in both visually normal neighbors. In 9711, one positive X changes from 28 to 29; no zero is unique to the failed present. Samples 14840-14845 join fence 83110 to the interval `(83104, 83116]`, with the marker drawn and no ambiguous association. Five argument origins rotate between approximately 95 MB and 114 MB offsets in the same resource, but that rotation is regular in normal controls 9705-9712. Changed record addresses do not prove identity of the represented object.

The scope of this observation is limited: 374,114 matching calls produced 24,151 selected samples, about 6.46 percent. These shader families were selected from embedded foliage names and associated pixel shaders, without prior proof of object or pixel ownership. Correct dimensions of their first selected calls therefore do not establish correct instance data, descriptors, mesh outputs or the unselected calls. The next probe needs to observe the actual work or relevant inputs of those operations. This active-window failure also rules out claiming that argument instrumentation always masks the broad loss. External `present-9710-audit`, `temporal-structure-120` and `temporal-native-main` preserve the exact operation identities, fence intervals, controls and images.

### GUARDS32 with a prepared cache: no performance win

The standalone preload in session 88828 completed in 1,224.75 seconds without starting the title. It attempted all 185,478 known pipelines, reported 1,492 without a host pipeline and no child-process crashes, the same refusal count as the HOT0 preparation. Matching counts do not prove identical refused identities. Its final library contained 11,185 of 11,362 requested loading/slow pipelines; that request set depends on observed compilation times and is not directly comparable to the earlier library's size. The receipt and log are in the external `issues/mesh-guards32-preload-1130` directory. The binary, launcher and helper hashes were checked before and after preparation and again before measurement; no Rust source changed between the HOT0 and HOT32 profiles.

`mesh-guards32-lite-1130-1130-0727`, session 58094, used the same executable, MESH_FIRSTLANE=1, command/list timing, scene and switches as `mesh-first-lite-1130-1130-0644`, changing SHADER_HOT from 0 to 32. PRELOAD=0 reused that verified preparation. No video, build or other agent task ran during the measurement. It completed without crash, device loss or a reported freeze. Twelve complete blocks selected by timestamps in `[1796034617,1796034677)` contain 1,917 intervals totalling 61,054.4 ms: **31.848931 ms mean, 31.398228 FPS**, p50/p95/p99 **29.9/43.6/92.2 ms**, maximum 152.4 ms. HOT0 was 29.175287 ms, 34.275584 FPS and 28.6/36.7/44.7 ms. These are one ordered pair of diagnostic runs, not a balanced performance experiment or plain-release acceptance.

Weighted command time rose from 21.73199 to 24.05879 ms/frame; the direct-list union rose from 23.83941 to 26.18655 ms/frame. List/prelude counts stayed close (236.68/72.69 per frame in HOT32). There is no compute-queue timing block. Hair-shadow-mask generation, present once in every frame in all twelve blocks, rose from **2.24431 to 3.91953 ms/frame**, despite its smaller IR. The decal reduction stayed at 1.42157 against 1.41923 ms; the hot draw stayed at 0.85001 against 0.85169. Gather Classified fell to 0.66740 from 0.84876, and the previously identified tree-batch cull fell to 0.12752 from 0.54834, while another compute program appeared at 0.6424 ms/frame. The top40 lists are censored, so absence in one arm is not zero and these changes alone do not establish equivalent work or individual causal speedups.

Reported GPU core/memory clocks were 2700/10501 MHz in both runs, with encoder usage zero. The report's memory sampling still shows paging (1,208.5 pages input/s against 822.3); this pair does not isolate a tail-latency cause. A pieces-refused warning appeared once during boot, 2.55 seconds into the log, before the world and measurement. The final screenshot contains hair, palms, bushes and the potted plants; a single image cannot certify absence of the intermittent defect. The run's `lite-summary` retains weighted blocks and source lines. **GUARDS stays off: the measured result does not justify enabling it.** Further shader work will use a separate opt-in change and a fresh baseline. Sixty real FPS and a clean long visual run remain outstanding.

### Literal-false wave votes: semantic gates before performance measurement

The opt-in SHADER_HOT bit 64 removes only an exact declared `dx.op.waveAnyTrue(113, false)` with its required signature and attribute. Its false branch then enters the existing fold/dead-code cleanup. The loop body still executes once; variable votes, other declarations and side effects are preserved. The measured decal kernel contains thirty such artificial backedges, but the NVIDIA compiler may already eliminate them, so fewer DXIL instructions are not a performance result. HOT remains zero by default; HOT=1 includes the new experimental bit along with the other optional passes.

The CPU before gate failed four of six cases for the intended missing transformation; the after gate passed all seven, including a variable three-iteration loop, an alternative join predecessor, one execution of stores/barriers, finish integration and twenty-three negative matcher cases. Five existing paired-wave GPU cases passed separately at HOT0 and HOT64, with all ten DXIL containers validated. Their sizes were identical, so these are compatibility controls rather than evidence that a changed shader executed.

An additional synthetic compute gate explicitly requires an IR change, different and smaller validated DXIL, a hardware NVIDIA adapter and a clean D3D12 debug collector. Two groups of thirty-two threads execute both sides of a root-constant branch in both variants. All 264 UAV dwords are compared with an independent expected result, including guard records, an atomic body counter, loop/join values and a post-join marker. The first attempt stopped at DXIL validation because the fixture declared an unused raw-resource flag; removing that test-only flag resolved it. Session 98121 passed the exact ignored test: HOT0 was 2,328 bytes, HOT64 was 2,264 bytes, and all four GPU executions matched with no debug warnings/errors. External `issues/gates-votes-gpu-delta2` retains the command result and source hashes. Translation coverage and live performance remain pending; this gate demonstrates observable equivalence of one transformation that actually occurred.

The first real eight-program comparison, `votes-offline-1130-eight1` (session 57771), found a further case before any preload or title execution: HOT0 validated all eight, while HOT64 validated seven and rejected the decal program. All eight emitted DXIL and no pipelines were created. Removing its thirty false backedges makes header phis with an undef entry single-input; existing phi folding then exposes fifty literal-undef Select data arms, which the DXIL validator rejects. The control's loop phis had hidden those operands from this validation rule. A narrow VOTES-only repair now chooses zero of the exact scalar type for the literal-undef data arm while preserving the condition and the other operand. Replacing the entire select with the other operand is not generally valid when that value may be poison; see [LLVM's undefined-value rules](https://llvm.org/docs/LangRef.html#undefined-values). The failed pair, validator notes, binary/source identity and failure receipt remain external. HOT stays off; synthetic GPU success does not make this rejected program suitable for live measurement.

The new undef regression failed before the repair as intended: session 5790 had three CPU failures and two passing controls, and session 65676 validated HOT0 then rejected HOT64 for the literal-undef select. After the repair, session 71726 passed all five CPU cases and session 15461 validated both select orientations at HOT0/HOT64 (1,716/1,656 bytes). These cases cover exact supported scalar types, a potentially poison other arm, literal conditions, and preservation of undef PHIs, conditions and omitted resource operands. Review also identified a separate SELECTS interaction: its old snapshot or early extraction of a phi arm can bypass the repair. Session 42495 reproduced both CPU failures with its defined-value control passing; session 11195 validated HOT0/64 and rejected HOT80 for writing undef to a UAV. The combined path now refreshes the select snapshot after refinement and postpones extracting an unresolved phi arm until a later fold resolves it. A resolved defined value remains eligible for extraction. Independent review found no remaining issue in this delta.

The final undef CPU gate passed all eight cases in session 38533. Session 63055 then passed the two exact DXIL gates: four HOT0/64 validations of the original fixture and eight validations of the combination fixture at settings 0, 64, 80 and 1 (ALL=126), across both orientations. The combination sizes were 1,716/1,656/1,648/1,648 bytes. The exact NVIDIA gate also passed again in that session: changed DXIL remained 2,328/2,264 bytes, and all four 64-thread executions matched all 264 expected UAV dwords with a clean debug collector. External `issues/gates-votes-undef-*` receipts retain source hashes and markers. Full workspace gates, rebuilt real-program validation and preload follow; no live performance result is claimed.

The rebuilt release passed the real eight-program comparison in session 2346 (`votes-offline-1130-eight2`): sixteen of sixteen variants validated and no host pipelines were created. A separate audit in session 59172 confirmed that all eight HOT0 containers are byte-identical to the earlier control, and all eight HOT0/HOT64 barrier-mode multisets are equal. Only the decal program changed: 34,876 to 31,772 DXIL bytes, 4,360 to 3,976 nodes, 857 to 625 phis and thirty to zero literal-false votes. Its eight mode-8 barriers remain. The new release and runner identities, source/setting manifest and audit remain external. A new pinned HOT0 preload started in session 85564 after these checks; performance and long visual results are still pending.

### Prepared HOT0 baseline and the BAR census

The pinned HOT0 preload finished in session 85564 in 609.24 seconds. It processed the 185,478 known pipelines, reported 1,492 without a host pipeline and zero crashed children; the final library contained 11,185 of 11,362 requested pipelines. The completion receipt matched the release, runner, launcher, settings and cache marker before both subsequent runs. These counts do not certify the identity of every refused pipeline. Receipts remain external in `issues/mesh-votes-hot0-preload-1130-r2`.

The diagnostics release, with command timing, mesh queries, argument trace and video disabled, completed `mesh-votes-hot0-untimed-1130-1130-0859` in session 14852 without a crash or freeze. Its 3,204 intervals total 91,365.9 ms: **35.0678 FPS, 28.5162 ms mean**, with p50/p95/p99 **27.4/42.3/50.3 ms**. The first selected block slightly crosses the window boundary; the 17 estimated interior blocks give 35.0547 FPS and 28.5268 ms, so that boundary does not explain the result. This is the reference for this binary and settings, not a causal comparison with an older plain or instrumented release.

Extra existing shadow/census logging does not support prioritizing CPU snapshots or comparisons of BAR windows: no BACK_CLASS line exists in the whole log although shadow INFO is active, and its emitter omits only when all seven counters are zero. All 89 preparation samples in the measured window report 0.0 ms for snapshots. This does not prove that every possible CPU BAR read is absent. Window refreshes averaged 7.02 MiB/frame and 0.933 ms aggregated across threads; card copies with shader writes averaged 22.35 MiB and 4.021 ms of thread time. The scratch census named 0.578 MiB/frame in PC upload memory and 8.211 MiB in BAR memory. Named PC-window ranges averaged 0.606 MiB; ranges are not dynamic accesses or exact PCIe traffic.

The submission lock remained held for 23.10 ms/frame on average, including 1.69 ms of internal waits. Relay landing averaged 11.06 ms/frame in parallel; it must not be added to the lock as serial frame time. PCIe RX/TX averaged 6,213.9/1,961.8 MB/s, still not fully attributed by the sends/fetches and census. External `issues/bar-census-baseline-1130.md` and JSON retain units, source lines, periodic-mean qualifications and memory details. There is no measured basis here for replacing BAR loads or increasing memory caps.

### Native video and clipping loss in vegetation

The prepared HOT0 release completed `mesh-stats-hot0-long-1130-1130-0905` in session 50390 without a crash or freeze. Native mesh statistics observed 368,284 physical calls over 4,096 frames, with 24,576 exactly matched, trusted coverage/result pairs, no missing query calls, no replay ambiguity and no overflow. Six PSOs were present; one requested shader family was absent and must not be treated as zero work. The 120-second video ends before the query window, and its first roughly five seconds precede that window. Its instrumented timing is not an FPS acceptance result.

All 7,200 video labels decoded confidently. Independent temporal-structure scoring selected frames 8,229 and 9,204, with stable control regions. Native before/bad/after images confirm that palms including trunks, hedges and potted vegetation disappear for one presented frame and recover. The character, hair, pots and the surrounding scene remain in these two failures. This confirms this vegetation defect; it does not dismiss the user's separate hair observation or identify every affected object.

One PSO keeps twelve measured physical operations in each neighboring frame. At frame 8,229 its mesh invocation, mesh primitive and clipper-input counts all remain 14,464, while clipper output drops from 11,394/11,395 in the neighboring frames to 3,632 (68.1%). Pixel invocations fall 42.5%. At frame 9,204 its mesh count changes only from 17,280 to 17,152 (0.74%), but clipper output falls from 14,043/14,047 to 6,017 (57.2%) and pixel invocations fall 67.4%. Another PSO using the same mesh program retains its 44 calls and increases clipper output by about 7% in both failures. These are native per-PSO counters, not object-level attribution or proof of correct mesh positions.

The loss is already visible in clipper output, so a pixel-stage discard or sample mask alone does not explain these counters. Incorrect positions, transforms or shared inputs remain hypotheses. The first-operation argument samples around frame 9,204 alternate between 27 and 28 groups with raw and final values equal; they do not cover all twelve operations. No argument sample was attributed to frame 8,229. The next bounded probe reports each existing physical query separately, preserving all fourteen counters and latest-fence identity, before selecting a narrower input investigation. External `mesh-stats-native1/candidates-8229-9204` in the run retains the comparisons, exact shader/PSO identities and source records; native images remain outside the repository.

### Reviewed CPU candidates and per-operation reports

Two further CPU candidates are integrated behind default-off switches. INDEX_HEAP_SPANS adapts the GPL incremental span index from the mandy project, commit `d367675c705c758f731ae9eb603839a4ebb2283c`. It preserves observed slots, copy identity, invalidation, rotation, warm/backlog and refresh-cache decisions, while maintaining copy spans incrementally. Removing the last member at an endpoint dirties that copy; pending removals finish before publishing spans or transferring backends. STEPS_APART_LAZY defers collecting split refresh aliases until a selected Copy needs them; its control calls the original collector. Neither candidate has a measured local FPS gain, and both remain off.

The per-operation MESH_STATS_OPS report is also opt-in. It exposes the existing query's fourteen words, physical/PSO ordinals and direct/indirect metadata without adding GPU queries, copies or waits. Its 65,536-row quota is cumulative, and aggregate coverage counts omitted rows. Emitting these rows holds the existing landing lock and can perturb timing; this is a visual diagnostic, not a performance run. The external adapter requires exact source-log identity, complete native coverage, matching command totals and sums of all fourteen counters. It validates the retirement-fence/PRESENT join and rejects an entire observed PSO/present when any member operation is missing, ambiguous or invalid. Forty-four synthetic parser fixtures passed, followed by independent static review.

The focused integrated gate passed in session 95503: all seven span-index oracle tests and eleven mesh-statistics CPU tests passed. The real dependent-copy/fill gate passed for the original collector and for both lazy alias-search variants; each executed all 48 copies on the card and compared output and untouched regions. Session 45983 then passed the NVIDIA mesh-statistics gate with per-operation reporting enabled: all eleven native scenarios remained correct, with only the two expected empty-dispatch warnings. Its workspace tests and asset policy passed, but both Clippy configurations rejected a now-derivable BufferSweep Default implementation. That small integration issue was corrected by deriving Default, and the release build was withheld until the complete gate rerun. Live candidate measurements and a new per-operation video still follow.

The complete rerun passed in session 9365: both Clippy configurations, workspace tests and asset policy (427 files). The GPU suite passed 880 tests with 47 ignored; the shader suite passed 427 with eight ignored. The diagnostics release then built successfully. Its pinned HOT0 preparation, `issues/cpu-ops-hot0-preload-1130-r1`, completed in session 47891 in 68.92 seconds, reusing the 185,478 already-made entries and loading 11,189 of 11,366 library entries. Zero new attempts does not establish that previously refused pipelines became available.

The new release completed `mesh-ops-hot0-long-1130-1130-0953` in session 78711 with both CPU candidates off. Native and OPS parsers each ran once and accepted all 4,096 observed presents (frames 6,869 through 10,964) and all 54,720 physical operations. There were no schema errors, gaps, replay ambiguities, orphan rows, quota omissions or mismatched counter sums. The selected PSO issued 12 to 15 indirect calls per present; ordinals cannot be assumed to identify the same object across frames. A separate argument probe has 4,046 samples and does not cover the arguments of all those calls. External `mesh-stats-ops1/coverage-audit.json` pins these results.

The 120-second video has 7,200 confidently decoded labels and 3,672 distinct presents. Native inspection of the first strong temporal candidates found the character's scheduled jump occluding plants, not disappearing vegetation. This is a rejected visual alarm, not proof that the intermittent defect is absent. The run also logged one 4.13-second world pause before the measurement/video interval, dominated by pipeline preparation. Its measured p50/p95/p99 were 30.3/46.1/54.0 ms under per-operation instrumentation and recording; these are not performance acceptance results. No default was enabled.

### Nsight hardware-counter access

The official NVIDIA Nsight Graphics 2026.4 package and extracted profiler executable passed Authenticode verification. An administrative source image was extracted with MSI `/a`; no normal product installation or driver permission change was performed. After correcting two launcher setup errors, `nsight-hot0-1130-r3` connected to the presenting game but stopped before collection with `GPU Performance Counters unavailable`. It produced no GPU trace. [NVIDIA documents administrative execution](https://developer.nvidia.com/ERR_NVGPUCTRPERM) as one way to satisfy this restriction. A bounded, explicitly consented one-shot collection is being prepared; the counter-permission failure is not a repository or connector read-only failure. The existing timing and native query measurements remain the available evidence.

The reviewed r4 plan now pins the new release and successful HOT0 preparation. It requests a one-second Ada Top-Level Triage trace after 180 seconds, with shader sampling, unaltered clocks and the existing rendering settings. The exact administrative command was handed to the owner through CoS for Windows UAC consent. No elevated process or global counter-permission change was initiated by the agent; the handoff itself creates no trace. The wrapper rejects a busy game/build and uses the existing capture lock. Its completion receipt and actual output still require inspection after the owner runs it.

### Native mesh statistics probe: integration and CPU checks

A diagnostics-only MESH_STATS switch now brackets matching physical DispatchMesh/ExecuteIndirect operations, including a single query around each merged run. It shares the existing trace window and filters but observes every matching physical operation rather than the argument probe's first-per-PSO/frame sample. It records raw native pipeline counters and explicit coverage, with a bounded shared query/readback pool. Query slots remain owned until the recording is reset or discarded and its latest fence has retired; repeated executions are labeled ambiguous, never multiplied into fabricated results. Unsupported capabilities, device removal, allocation limits and missing results are gaps rather than zero work.

Its coverage begins at the physical emission hook. Calls rejected earlier for a missing/incompatible PSO or failed preparation do not automatically create a MESH_STATS GAP or enter its physical-call count. Complete coverage therefore applies to matching operations that reached the hook, not every attempted title draw. An absent report must not be read as a numeric zero. The earlier log's broad "without a host pipeline" counter is dominated in neighboring reports by the disabled ray-tracing structure builder, rather than new pipeline creation failures; those sampled reports are not aligned precisely to the failed present.

Two integration compile errors were corrected, then all eight CPU tests passed in session 87322. These cover slot ownership/reclamation, latest-fence replay handling, complete-only resolve ranges, physical merged-call counting, all fourteen counters/overflow and bounded metadata.

The separate NVIDIA hardware gate passed in session 54458. Eleven synthetic scenarios compare every meaningful image byte and an explicit PS atomic counter, including guard bytes, with and without inserted queries. Direct, immediate indirect, counted and held merged calls agree; a two-record held run creates one query, while two physical direct calls create two. Actual HostList close/resolve, pending A/B reexecution, landing, reset and quarantine are exercised. The last result is read once after B; an earlier completed A is not mapped while B is pending, and discarded diagnostic ownership cannot recycle its slots before B retires. Direct/immediate setup uses the production query primitives but does not exercise State::prepare or the title pipeline translator.

For one known 32-thread group, the native counters were MSInvocations=32, MSPrimitives=1, clipper input/output=1/1 and PSInvocations=256, matching 256 UAV increments and a full red target. Two groups doubled these counters across the direct, counted and merged routes. The zero-group control had fourteen zero counters. Degenerate output retained one MS primitive and 1/1 clipper counters but produced no PS activity; explicit primitive culling retained one MS primitive with no clipper or PS activity; pixel discard retained 256 PS invocations/UAV increments while leaving the target clear. These are observations of this synthetic program on this driver, not universal counter-unit or per-object guarantees.

The first hardware attempt stopped at a test-only Windows binding signature mismatch. The second completed all numerical/output/lifetime assertions but rejected fixture warnings. The final fixture supplies the matching optimized render-target clear value and requires exactly the two EMPTY_DISPATCH warnings generated by its intentional zero-group controls; all other warnings/errors and discarded debug messages fail. The callback observes messages even if the host relay drains InfoQueue. External `issues/gates-mesh-stats-gpu3` retains source hashes and all raw counters. A long visual capture in the title is next. MSPrimitives alone is not visible geometry: translated shaders can declare maxima and emit degenerate primitives, and the native culled-primitive capability is tri-state. The capture will compare MS, clipper and pixel activity with the retirement intervals around a visually confirmed failure.

The integrated sources passed all four required workspace gates in session 86992, recorded in `issues/workspace-1130-stats-votes1-results.json`: default and all-features Clippy with warnings denied, workspace tests, and asset policy (422 files). The GPU crate's default suite passed 873 tests with 47 ignored; the shader crate passed 419 with 6 ignored. The diagnostics-only CPU tests and exact ignored NVIDIA gates above were run separately. The new release and title-level measurements still follow these checks.

The post-undef workspace run, session 82596, passed both Clippy configurations and policy (424 files), but the parallel GPU suite failed `fresh_memory_goes_up_where_it_was_written` with an empty later dirty range (872 passed, one failed, 47 ignored). The exact isolated test passed in session 24681. Inspection found that this test drove the process-wide `ask_once`/`ask_once_end` submission state without the existing cross-module test lock; the neighboring tests and submission helper already acquire it. The test now acquires `ask_once_test_lock` for its whole scenario, keeping every data/dirty-range assertion. This fixes an isolation defect in the fixture; it is not evidence of the title's flicker cause. The failed gate prevented the release build. The subsequent complete run, `workspace-1130-stats-votes3` in session 86243, passed both Clippy configurations, workspace tests and policy (424 files). The GPU suite returned 873 passed/47 ignored and the shader suite 427 passed/8 ignored; the build followed those successful gates.

## The flicker and the frame, 30/11 (RTX 4070 SUPER, the street save, quick `ab` builds)

How: `fps-visual.sh` (120 s of native video beside the measure), `VICTORY_AB=2,...` factorials, and `pops.py` (outside the repo): frames that differ from both neighbours where the neighbours agree, counted in the right 38 % of the picture (palms, hedge, pot; the character's own moves are left of it) and told apart by phase. Video costs about 3 ms, so levels below are with it unless said.

- The Nsight run r4 did not crash: the title's own hang watchdog ended it (its write to 0, `hooks.rs` WATCHDOG). Under Nsight the pipelines are cold (2,600 in the queue as the world came in), its main thread stood for some 30 s and it ended itself. Use `VICTORY_NO_WATCHDOG=1` in such runs.
- `VICTORY_CBV_SNAPSHOTS` (on): a table made afresh in a list kept its constant bytes over the title's copies and over the cut of the list at a wait. Six GPU cases failed before and pass now (cbv_tests). In the game some 5,000 tables a second had been kept over a cut, where their bytes lie in scratch memory another list may have by then. No cost (44 and 48 pairs: +0.05 ms). It is not the flicker by itself: 161 against 155 bad frames (cbvab1, with `PAIRED_LANES=1`).
- `PAIRED_LANES=1` is: with it (cbvab1-1130-1028) 77 of 1000 distinct frames lost foliage or hair with the fences at the send and 10 of 1000 without them; with it off (p0ab3-1130-1044) 3.2 and 3.3 of 1000, most of those cars and the character's arms. One real loss in about 120 s is left (p0ab2 113.0 s, p0ab3 110.2 s, p0ab4 31.2 s: palms, hedge and pot plants for one frame, hair kept); it came with the fences at the send and without. Not explained. It costs frames too: the hair shadow mask alone was 2.24 ms of the card with it (mesh-first-lite) and nothing was over 1.1 ms without (gtl, 29/11). Off in the launchers.
- `EARLY_SIGNAL` with `PAIRED_LANES=0` (p0ab3, 48 pairs): -1.35 ms, 41 pairs better, and no more bad frames than without (7 and 7). On again. Why it is worth that: without it the frame is (the title + the line + the card + the landing) / 2, as the title has two frames in the air at most; with it the frame is the longest of them.
- `VICTORY_LAND_NEWER` (on): with the fences at the send some 1,000 dwords a frame were no longer what was last seen of them when a landing came to store a shader's older bytes there (the title uses the memory again); they stay now. Flat (44 pairs: 0.00). `DECLARE_PAGES` +0.15: off.
- `MARKS` with that base (p0ab4-1130-1052, 51 pairs): -0.90 ms, 40 better, p95 +1.2; `PLACED_BEHIND` -0.50, 35 better; no bad frame more (2 and 4 of 2,400). On. Without the fences at the send MARKS is flat (p0ab2: -0.10).
- `DECLARE_LEARNED` -0.60, -0.70 (cbvab1, p0ab3): on. `INDEX_HEAP_SPANS` -0.50, -0.10 (p99 -1.9, -2.1): on. `STEPS_APART_LAZY` -0.40, 0.00: off.
- Level in p0ab4 with the video: 23.3 ms p50, 30.5 p95; its phases with MARKS and PLACED_BEHIND 20.1 to 20.6 ms.
- Level with these defaults, no video, 90 s (dl2-1130-1057): mean 20.97 ms (47.7 fps), p50 20.7, p95 27.9, p99 34.3, no freeze, no warning. The last plain run before (ordered-novideo-1130-0445): mean 26.6 (37.6 fps), 24.5, 43.0, 49.1. The submitting thread has 15.6 ms of CPU a frame with MARKS and PLACED_BEHIND (18.6 without) and stands the rest; long and short frames alternate (lag-1 correlation -0.53).

### What limits the frame at 20 ms (30/11, later)

- tl30-1130-1103 (diagnostics, `TIMING=lite`, a timeline): the card has 16.5 ms of commands a frame, 85 % busy, idle 3.4-4.0 ms of which 2.7-3.3 behind the line. The line: asking 3.3, front refreshes 5.4 (8,350 copies, 7,530 of them copy nothing), deferred steps 3.8, card copies 3.7, plan 1.2; 58 fork-joins a frame (8.1 ms worked, 3.3 waited for); `DECLARE_LEARNED` took the card's fills from 10.7k to 196 a frame.
- us1, us2, us5 (stacks sampled from outside without admin, `<data dir>\tools\ustack`): `State::tables` is 62 % of the list threads' CPU (90 ms a frame over six), 27 % of it `make_listed_with`, 17 % making views (12,400 a frame, 74 % of them made before: tf2), 5.7 and 3.9 bringing views up to date, 2.3 the `ab` census. 8,200 tables a frame of 8.6 slots, 6.6 of them named; 46 % hold, constants aside, what another table of the frame holds.
- mimalloc (cargo feature, now the default of `victory`): CPU of the process 273 ms a frame against 294 to 311, submit 13.6 against 15.6; mim1 20.70 mean, 20.3 p50 against dl2 20.93, 20.7 (one run each; -0.3 ms in mi0/mi1 too). The submitting thread had 12 % in the process heap.
- `VICTORY_LIST_HIGH` (the list threads at the highest priority of the class): -0.64 (cpuf2, 92 pairs), -0.59 (vm1, 87 pairs), CPU -3.4, -2.1: on. The frame's lag-1 correlation went from -0.54 to -0.22.
- cpuf1 and burn30a measured nothing: the names in `VICTORY_AB` need their `VICTORY_` (a placebo run of 87 pairs: the noise of one switch is +-0.09 ms).
- Flat in the CPU-full frame too (cpuf2, 92 pairs; vm1, lm1): `TABLES_FAST` (its stamp moves and its 4,096 pairs a thread are emptied every two frames), `TABLE_REST` +0.41, `LISTED_LEAN` +0.39, `REST_LEAN` -0.13, `HEAP_QUIET` -0.27 then +0.05, `WIDE_JOIN_ATOMIC` +0.21, `FILL_BATCH`, `PLAN_ONCE`, `STEPS_APART_LAZY`, `FAST_POLL=8`, `LIST_LAZY`, `TEXTURE_SKIP_NON_TEX`, `THIN_WAKE_IDLE`, `WAKE_LAST_LIST`, `DESCRIPTOR_FAST`, `ROOT_SRV_FAST`, `BIND_PIPELINE_MEMO`. `WIDE_FILLS`: submit -1.3 ms of CPU, frame 0.0 to -0.2, CPU +1.7. `LIST_MORE` with `LIST_HIGH`: 0.0, p95 -1.2, CPU +4.3. `LIST_FEWER` +3.4. A cache of descriptors by what they show for all list threads (patch `view-memo-cbv-straight-1130`): list CPU -0.5 ms, frame 0.0; constant buffers not looked up among the list's views: 0.0. Both dropped: the cost is the cold memory of the look, not the call.
- Causal slopes with `LIST_HIGH` (burn30c, burn30d): list threads +22 ms of CPU: mean +0.31; card +4 ms: mean +0.74, p95 +3.2; submitting thread +1.2 ms: 0.0, +3.5 ms: +0.83 (it has 1 to 2 ms of slack and is at the edge); the title's presenting thread +1.6 ms and the landing: 0.0. Without `LIST_HIGH` the list threads had +1.67 (burn30b). No stage alone holds the frame now: title, line and card are all near 19 ms.
- Long frames (ul1, ul2: stacks of 70 s told apart by the frame they fell in, `VICTORY_PRESENT_LOG`): 14 % of the frames are over 1.2 times the median, 28.1 ms against 19.0. In them the title's main thread polls 9.4 ms (1.7 in the others) for the fence of the frame before: it lets one frame be in the air behind the one it begins (a ring of two fences). The line has in them 5.4 ms more of waits (its helpers' joins 1.6, `relay_wait_as` 2.1, no work 1.6) and the sweep (`let_go_idle`, 0.9 ms on the submitting thread, one frame in 12).
- `VICTORY_FRAME_INTERVAL_MS=12.5` (pace1): the same times, so the 60 Hz clock does not hold the frame.
- Release builds, 90 s, no video: rel30a (release, mimalloc, `LIST_HIGH`) mean 20.56, p50 19.8; pgo30a (the same by `scripts/pgo.sh`, trained in the world) mean 20.30 (49.3 fps), p50 19.2, p95 28.5, p99 33.0.

### Nsight on the world, and the first round of agents (30/11, afternoon)

- nsight-1130-r6: 90 ms traced at 200 s, inside the loading screen (cold pipelines under Nsight: about 2,600 made again, the world stands 99 s): useless. r7 (420 s, 90 ms, shader profiler) and r8 (400 s, 60 ms, `VICTORY_MARKS=1`, exported) are the world.
- `VICTORY_MARKS=1` (diagnostics): each title command in a named event, so Nsight gives ms by program. The recipe: `--auto-export` works with a short trace and memory free; the MCP server (`ngfx-mcp.exe --tool-discovery flat-detailed`, client `<data dir>	ools
gfxq.py`, `nsmark.py`, `nsperf2.py`) reads the trace.
- r7: graphics engine active 94.8 %, shader units' throughput 12.7 %, VRAM 17 %, L2 8 %; the front end stands in waits for idle 46 % of the trace; compute warps wait for registers 56 %; warp slots empty 45 %. PCIe reads 110 MB a frame (the writes are Nsight's own). 7,800 dispatches and 4,400 draws a frame on the card; 2,440 barrier calls; 690 dispatches and 1,100 draws of the list's commands do nothing (empty indirect).
- r8, ms of the card a frame by kind: dispatch 3.95 (892), compute indirect 3.11 (742), mesh indirect 2.62 (2,094), mesh 1.0 (678), full-screen indirect draws 0.96, DLSS 0.88, draws 0.5, alias copies 0.24: 14.4 ms busy and about 5 idle of a 20 ms frame. Heaviest: one compute 1.15, one full-screen draw 0.89, DLSS 0.88, three computes 0.25 to 0.45; the rest is 1,500 small dispatches of 2 to 4 us, each alone between two waits (the title's own barriers). The card fits 60 frames a second; the chain behind it does not.
- Hardware counters (pmc1, `<data dir>\pmc.sh`): 0.76 instructions a cycle over the process, the title's job threads 0.47, list threads 0.94, wide threads 0.23.
- agt1 (SWEEP_ASIDE, PLACED_EXACT, BATCH_PAST_WAITS flipped from the start): the title's own hang watchdog at 129 s, in loading. agt2 22.2 p50 (memory full), agt3 without those three: fine. `TABLE_MEMO` list +1.9 and CPU +3.0, `LISTED_ONE` -0.12, `HOLD_LATE` +0.12, `RAW_AT_KNOWN`, `FILL_MERGE`, `SIEVE_WIDE` flat.
- fe1, fe0 (`FAST_EVENTS` on, off): mean 21.07, p50 20.5, CPU 277 against 21.20, 20.0, 276: flat.
- thr1 (97 pairs, other builds running beside it, level 28 ms): `TITLE_WIDE` mean -0.34 +-0.20, `TITLE_RECORD_PRIORITY` -0.20, `TITLE_RECORD_WIDE` 0.0, `ASYNC_COMPUTE` 0.0 (CPU of ours +0.34, submit +0.21), `BATCH_PAST_TEXTURES` +0.18, `BARRIER_PRECISE` 0.0 with list CPU +1.0: none.
- `MEM_64K_PAGES` (probe in `<data dir>	ools\pages64`): accepted everywhere but in sections, no gain in random access over 1 GiB (99.0 against 102.1 ns): not built.
- prof30a's walk back from the presents: 4.0 of 33 ms the title's threads ready and not running, the wide threads ready 15 % of the time (2.5 times what they ran) below the list threads of `LIST_HIGH`.
- The process has some 1,000 exceptions a frame, of which about 275 are write faults of guarded blocks (4.4 ms a frame of waiting for the guards' lock, summed).
- hh1 (82 pairs, level 22.0 ms): `HELPERS_HIGH` (the threads the submitting thread waits for at its priority) p50 -0.23 but p95 +2.83 and CPU +9.35: out. `TITLE_HIGH` (the title's threads at the list threads' level) +0.11, `LIST_AWAY` (list and wide threads off the processors the title pins) 0.0: out. `LAND_EARLY` (a landing tells its waiters once the copy-back is done) mean -0.29 +-0.15, p95 -0.76 +-0.61: not settled, stays off. The twins' early exit (now on unless `VICTORY_TWINS_WRITTEN_FLAG=0`) -0.05: exact, a lock less a draw.
- pmc2 (`<data dir>\tools\pmc.wprp`, Zen 5 events by family 26 model 68): 63 % of the process's cycles retire nothing because a load is not done (title's job threads 66 %, list threads 65 %, wide 73 %), 14 % because the front end has nothing (title's job threads 17 %); page walks 2.6 (data) and 0.6 (code) a thousand instructions in the title's job threads, 0.6 and 0.16 in the list threads. The frame is bound by memory, not by arithmetic.
- The process takes 32 to 47 thousand page faults a second (nearly all write faults of guarded blocks and first touches), 1.1 to 1.6 CPUs of kernel time of 10.5.
- Dropped from the branch of the day (their commits reverted): the tables switches, `SWEEP_ASIDE` and `PLACED_EXACT` (not measured, one of them or `BATCH_PAST_WAITS` hung the title in loading when flipped from the start; `BATCH_PAST_WAITS` stays, off), `HELPERS_HIGH`, `TITLE_HIGH`, `LIST_AWAY`. Kept without a switch: read locks for staging, written hosts and targets; the front joins' table kept; the taken-range prefilter; the XMA decoder's code tables and 8-byte peek; the lost token of `fast_wait`.
- Ceilings of the draw path (ab build, mean / p50 ms; `VICTORY_NULL_*` are experiments, the picture is wrong in all of them):
  - nul2 (60 Hz): normal 21.2 / 20.8; `NULL_DRAWS` 17.8 / 16.7; with `NULL_COMPUTE` p50 16.7 (the title's threads 98 ms of CPU a frame, the list threads 6.6); `NULL_COMPUTE` alone 46, because the title then culls on garbage.
  - ng1 (interval 8.333 ms): normal 21.0 / 20.2 (list threads 88.5 ms of CPU a frame, submit 14.5, the layer's rest 37, the title's 118); `NULL_GPU` (all the CPU work, no draw or indirect work on the card) 20.1 / 19.0; with `NULL_GPU_CS` 19.7 / 18.2; `NULL_DRAWS` (list 23, submit 9.6) 17.2 / 15.8; with `NULL_GPU_CS` 16.5 / 15.0. So the CPU of the draw path is worth about 3 ms of the frame, the card alone about 1.3, and the title without either makes 60.
- fn1, fn2 (`FENCE_NOW`, ab build: a fence the title waits for is let go at its Signal, without a photo of the memory): the title crashes in loading, its frame block allocator hands blocks out again that our late reads still want. Not measurable without a photo of the frame's memory.
- nd0 (`VICTORY_NATIVE_DRAW=1`, first run): the title's hang watchdog at 178 s, in loading, with every translation and pipeline cold (the index tables are in the cache key). A first run of a new translator needs `VICTORY_NO_WATCHDOG=1`.
- `VICTORY_NATIVE_DRAW` M1 (a table's descriptors as a run of heap indices in one buffer, read by the shaders): the picture is whole at the first run with the right translations (nd0b, 4,600 draws, no warning of its own). Warm pair at 200 s with the same exe, 100 s each: nd2 (on) mean 23.1 / p50 21.2, list threads 94.9 ms of CPU a frame, against nb2 (off) 22.0 / 20.3 and 89.3. The stop rule (20 ms less list CPU in the first A/B) is not met: off; what comes next (views kept over lists) is on `claude/native-gpu`. Where the list threads' CPU goes with it (ns1): making views per list 19 %, readable 12 %, records read 5 %, root views 5 %, constants 8 %, hash maps' growth 6 %, `bind_inner` itself 13 %. Views kept over lists would give back some 17 ms, 11 below the old way: about 0.4 ms of frame by the slope of 0.033 ms a CPU ms.
- **Mini freezes.** Frames of 60 to 130 ms once a second in some runs and none in others (54 to 93 of them a minute in hh1, thr1, agt2, cpuf2, tf1, nb1, nb2, nd2, us6; 0 to 5 in us2 to us5, rel30a, pace1, ul1). All with under 4 GiB of commit left (56 GB of 59.9 committed) or under 3 GB of physical memory: `residency::pressured`. Under it the sweep freed every spare scratch chunk each second, on the submitting thread, and the lists of the next frames made them again. Now only what nobody took for a second goes (`VICTORY_SPARE_LOW`, on; `=0` as before). sl1 (in-run, pressure forced): mean -0.49 +-0.09 ms, p50 flat; the groups -0.8 mean. mf2, pressure forced: 3 frames over 60 ms in 70 s.
- **Freezes of 1 to 9 s.** The pipeline library was one file, 3.4 GB, written whole at each save (20 s apart when one pipeline was added): mf3 (xperf disk trace) wrote 6.7 GB at 1 GB/s by two saves onto the disk the title streams from, whose reads took up to 1.8 s; the pipeline workers waited for the save's lock meanwhile (a pass over the screen waited 2.5 s for its pipeline). Now a run stores into a file of its own of 128 MB at most (`host-pipelines-<n>.bin`), written at 60 MB/s beside the workers; loads look in every file. mf4 (pressure forced): largest freeze in the world 125 ms, 1.2 MB written. mf5 (as played): 0 frames over 50 ms in the last 62 s, p99 35.8, p50 19.7.
- **The rest of the freezes of 1 to 9 s** (mf2 8.7, 4.0 and 1.3 s; mf5 3.2; pgo30b 1.5; hf2 1.6, 1.7 and 1.2): `lazy::others_held`. A landing on demand suspends every other thread and waited until each suspension had taken hold, so one thread in a read of the disk or a long kernel call held the process for as long; the log showed a thread in 'a fault looked at' and nothing else, or every thread "waiting for a page" (hf3: the stacks, `E-GPU-FREEZE-STANDING`, a line the freeze watchdog writes now). Now only a thread on a processor is waited for (the others are stopped before they run again). hg1, hg2, hg3 after it: 8 frames over 80 ms in three whole runs, loads included, one over 300 ms (527 ms, nothing of ours in it), none over 1 s; before it 2 to 17 a run. The freezes came and went before too (hf3, hf4: none over 232 ms).
- The disks here: D: (SPCC, the game and the caches) sustains 210 MB/s of writes and answers 4 KiB reads in 12.7 ms meanwhile (0.13 idle): write to it slowly while the game runs. C: (ADATA LEGEND 900, 94 % full, the page file and the driver's shader cache) took 0.5 to 1.5 s for small reads at moments of a traced run (mf8), and does not in a test alone (2,700 MB/s, 27 ms at worst).
- The layer had no line about hitches below 250 ms (`VICTORY_FREEZE_MS`): use 55 in a run meant to find them. The frame line says now how many draws were dropped and how many pipelines are being made: 145 to 170 a frame are dropped with none being made, on and off alike.
- **Native draws, second part** (`VICTORY_NATIVE_DRAW=1`; `VICTORY_NATIVE_CONSTANTS` and `VICTORY_NATIVE_KEPT` on with it, both live). Why M1 was slower: every list made its own views (11,700 placed buffers and 14,400 constants a frame) straight into the visible heap, with a slot lock each. What the tables name (nc2): 23,000 tables and 92,000 entries a frame; constants of frame memory 14,400, placed buffers 39,000, buffer objects 13,000, textures 19,000, unordered views 4,700. The title makes 5,400 constant views (1.3 MB) and 11,700 placed ones a frame. The bytes of constants in its frame memory never changed after the view was made (14,377 looked at when a list was translated and 14,290 when submitted, none different); of small placed buffers 1.6 % did.
- `NATIVE_CONSTANTS`: the bytes go once, on the title's thread, into card memory the CPU maps; the list thread that first names the window makes its descriptor. A record older than three frames is taken the old way. First form (nk1 to nk4: descriptor on the title's thread, chunks of the lists' pool, which past 80 % of the card were PC memory): submit -2.8, list -5.8 ms but mean +0.41, p90 +1.4, title threads +3.0. Present form (nk7, 99 phases): list -5.2, submit -2.7, wide -2.2, p50 -0.40 +-0.08, mean +0.13 +-0.07, p90 +0.35 +-0.26.
- `NATIVE_KEPT`: views stay between lists in one lock-free table. nk7: list -5.1 ms, p50 -0.12, mean 0.0. First form (nk2, nk3) ran out of dynamic slots (p99 115 to 148 ms: too long a life, too slow a sweep); kept slots have blocks of their own now. nk7: longest frame 45 ms, no freeze.
- Both leave the mean where it was because **the card is the limit now** (nt1, the ceiling with no tables at all: mean 22.0 to 18.2, part of it the card drawing less): ntm1 and ntm2 (diagnostics, native) had nothing of ours queued 1.1 and 0.6 ms a frame, the card 95 and 97 % busy (base 85 %, 3.4 to 4.0 ms idle). Of 23.2 ms a frame in ntm2 the title's lists are 18.5; the rest is 4.7 ms: 290 gaps of 2 to 10 us between lists (1.3 ms, a part of it the stamps themselves), 8 of 50 us to 1 ms (2.4 ms) and 0.3 over 1 ms (0.9 ms): our sends, compares and steps. ntm3 (stamps in each of those) ran at 0.3 fps and says nothing.
- With the card the limit, tried again in one run each with the native draws on: `BARRIER_PRECISE` -0.06 +-0.06, `BATCH_PAST_TEXTURES` -0.13 +-0.06 (nk5), `ASYNC_COMPUTE` +0.71 +-0.06 with p90 +2.3 (nk9, 115 phases): none. nk8 ended by a panic of `CARD_PASS_JOIN`: only diagnostics builds made both compare pipelines, though `ab` builds flip it too (mended: any `ab` build makes both). A run started while others wait for the save copies nothing ("the save was not copied": ntm0, ntm2 the first time).
- Whole runs of the native draws, 60 s each, the same place: fin1v1 (on, before the merge of 5dcfea9f) p50 20.6 / p95 32.0 / p99 37.0 ms, no freeze; fin2v0 (off) 22.5 / 35.9 / 45.7 and fin2v1 (on, the same exe, with the merge) 22.3 / 37.2 / 45.7, 4 and 5 freezes in the world, most of them waits for host pipelines, on and off alike; a policy build ran in fin2v0's load. No difference that a frame shows, so `VICTORY_NATIVE_DRAW` stays off. It may pay when the card is no longer the limit.
- What the card does for us, cut (gp1-1130-1850, native draws on, 171 phases, all switches in one run, the PC in use beside it): `COMPARE_RARE` (new: of long declared ranges only the pieces found changed or sent lately and a quarter of the others are compared a frame; the compares read 8,000 pieces, 500 MB a frame, of which 200 changed) mean -0.48 +-0.11, p90 -1.32 +-0.24, submit +0.20: off by default, a shader's first write to a cold piece is found up to three frames late, and not at all if the title's bytes of that piece go up in between. `FILL_BATCH` (exact) -0.28 +-0.11, p90 -0.67 +-0.24, submit +0.23: one run, off. `STEPS_JOIN_READS` -0.18 +-0.11, `COPY_BATCH` -0.06, alias copies' barriers joined (`COPY_EXACT`) 0.00 +-0.12: removed. No freeze in the run. The 218 alias copies a frame have no exact cut: those that remain have a source written since, or at rest in a write state, where nothing tells whether a shader wrote it.
- **Corrections to the native draws above.** The CPU effects of `NATIVE_CONSTANTS` and `NATIVE_KEPT` (list -5.2 and -5.1 ms, submit -2.7) are against the first native form with both off, which itself was some 5.6 ms of list CPU worse than no native draws (nd2, nd3); what the whole is worth against `VICTORY_NATIVE_DRAW=0` was not measured in one run. The base of "85 % busy, 3.4 to 4.0 ms idle" is tl30, another executable; ntm0, the base with the same one, never ran.
- `FILL_BATCH` is on in the launchers since 30/11, by the owner's word, on one run (gp1). `COMPARE_RARE` was on with it for an hour and is off again: it is the shortcut 3721fd08 took out the same day, and `DECLARE_LEARNED` counts on the compare to cover all that is declared (`host/hot.rs`).
- A change only the card sees (passes of ours, barriers, programs) is to be tried in `victory replay` before a game run: `--skip-hash-passes --compare` alone gives the ceiling of the compares. The capture of 29/11 is refused (60 `Barrier` calls not recorded): a new one is needed.
- The native draws took `lower.rs` over the policy's 640 KiB (655,222 to 656,660 bytes). Any byte changed in `victory-shader/src` makes every translation anew (143 s of `victory preload`), so it is to be split with the next change of the translator; `host.rs` is under it again.

### What the machine costs, not the layer (30/11, evening)

Nothing here was changed yet; both changes need a restart of the PC and are the owner's. A probe outside the repo (`<data dir>\tools\vmcost`, `vmcost.exe` and `tlb.exe`) measures them before and after.

- **The memory controller runs at half the memory's clock**: memory 3198 MHz (6400 MT/s), UCLK 1599 MHz (CPU-Z report, 1:2). 63 % of the process's cycles wait for a load (pmc2), so this clock is on the path of all of them. Random lines over 1 GiB: 104 to 113 ns with 4 KiB pages; 16 MiB (second-level TLB and L3): 11.8 ns. To try: 6000 MT/s with UCLK = MEMCLK. What it gives the frame is not measured.
- **Windows runs on its hypervisor** (`hypervisorlaunchtype Auto`, VBS running with no service of it in use): page walks are nested, and a TLB flush of another processor is a call to the hypervisor (its leaf 0x40000004 recommends it). `vmcost`, 15 busy threads, quiet PC, two runs: `GetWriteWatch` with reset of 64 KiB 4.7 to 5.9 us, and 18 to 41 us of CPU taken from the other threads; map, touch and unmap of a view 9 to 18 us and 8 to 63 us; `VirtualProtect` of 64 KiB 1.1 to 1.2 us and 1.4 to 2.2 us. With 266 askings, 479 protection changes and 60 maps a frame that is some 6 to 15 ms of CPU a frame that no thread's profile shows as its own. How much of it goes with the hypervisor off is not known; INVLPGB is not offered to Windows either way.
- The console's own system backs every Win32 heap by 2 MiB pages; ours are 4 KiB. The title's CPU-only arena (XMem flags 0x21) is mapped in views of 64 KiB pages it moves, which Windows cannot back by large pages; the GPU arenas are write-watched, which large pages refuse. So large pages are not a switch of ours.
- `GUARD_HOT=40` (gh1-1130-1936, 79 pairs, a build and preloads of another session beside it, level 30 ms, so the frame's numbers are void): p50 -0.24 +-0.51, mean +0.99 +-0.89, CPU +3.1 +-1.2, submit +0.30 +-0.07, ours +1.7 +-0.2. The CPU columns say what it does: the copies of resting blocks cost more than their faults. Off.
- 15 ms is the title's own floor here: with no draw of ours at all (ng1, `NULL_DRAWS` with `NULL_GPU_CS`) the frame is 16.5 mean, 15.0 p50.

## The card and the memory, audited and cut (30/11, evening; RTX 4070 SUPER)

- **Command allocators** (`host/allocators.rs`, always on; `VICTORY_LISTS_PER_ALLOCATOR=1` is one for each recording): each host list and prelude had an allocator from when it was made, idle and empty ones too, and each grew to the largest list it ever held. A probe outside the layer (1,000 lists of 20 dispatches): 1,082 MB private with one each, 402 with 40 lists in one; recording them 12.6 ms against 4.7. In the game (gm2, diagnostics): 99 allocators for 1,647 lists and 2,786 preludes; the driver's 1 GiB reservations 1.6 GB against 3.3 (ntm2), private bytes grown while lists were made 0.5 GB against 5.4.
- **Host code of translations** (`Shader::dxil`): 611 MB in memory for 17,561 translations, needed only where a pipeline is made. It goes 30 s after the last pipeline and is read again from the shader cache: 0 MB in gm2.
- **The memory of the first send** (`VICTORY_FIRST_SEND_MB=1024`) stayed for the whole run, while a frame sends 25 MB: it goes 120 s after the last send over 48 MB (45 s in gm3).
- Whole run with the three (gm3, quick, the launcher's defaults, 90 s): RAM 13.8 GB in use, 8.1 private, commit 19.1, 2.2 GB of PC memory mapped by the card, against 18.5, 12.0, 23.3 and 4.7 (pgo30c, the same place and launcher). Frame mean not comparable: the PC's memory went from 6400 at 1:2 to 6200 at 1:1 between the two. gm3 p50 20.5, p95 28.8, p99 35.1 ms, two freezes (one in loading), no error. The final code in the profile-guided release (gm4, 40 s, other work beside it): p50 19.0, p95 27.8, p99 33.0 ms, no freeze, no error; 14.2 GB in use, 8.6 private, 18.7 committed, 2.4 mapped.
- gm1 and gm2 (the frame recorder on this PC): refused, it wants 1 to 10.6 GB beside the title. A capture of the world for `victory replay` needs a PC with more memory, or a recorder that writes its baselines out.
- **The card's frame** (r8, ntm2, tl30 reconciled): the title's 13.7 ms (dispatches 3.95, compute indirect 3.1, mesh indirect 2.6, mesh 1.0, full-screen 0.96, draws 0.5, alias copies of ours 0.24, DLSS 0.88), some 2 ms of ours (compares 1.36), 4.7 ms idle of which 2.8 in four gaps a frame of 200 us and more behind the line. It is bound by serial work (shader units' throughput 12.7 %, 105 W of 220), so no pass stands out.
- Two guesses are settled: `D3D12_TEXTURE_BARRIER` is 64 bytes on the console too, and the flags and accesses are those of D3D12 (beside `SYNC_CLEAR_UNORDERED_ACCESS_VIEW`, 0x8000). The title's waits name ALL_SHADING before and after, so a scoped global barrier would narrow nothing.
- What is left, by size. Card: the hair shadow mask (one program, 1.15 ms, a choice of picture); exact marks of stores for the 174 MB heap in place of the compares (0.7 to 1.2 ms, a translator change); the gaps behind the line (2.8 ms, the CPU side). Memory: windows asked for without a length (1.0 GB of 2.3 GB, 985 MB of it twice in card memory; not needed while the card has room); 4.6 GB committed in write-combined blocks of 32 MiB nobody names; the title's pages behind uploaded textures (1 GB at most, not known whether the title reads them).
- Refuted by the audits: empty indirect work (all of it 0.24 ms), block holes (13 % now, not 45), large pages, dropping the CPU side of title buffers (0.8 GB for a new submit path).
- **The 1.15 ms compute-indirect program is not the hair shadow mask** (offline, from the stock container, the card-base translation and the frame listings; nothing run). The shadow-mask program (the hair shadow-mask program) is another one (2.1 ms in the lite timing). This one carries the name a classified gather program: wave32 on the console already (no pairing, no group barrier, no LDS), an 8x4 group, 144 VGPRs there, 20 sampled maps and volumes, ten outputs of 180x102 and 60x34 (eight 2D, two volumes by path), every one a texture of the title's own (none placed in a heap, so none aliased in the listings). The translation has 11.9k IR lines, 1,680 selects (631 of them `select 0.0` from the legacy multiply on a host that is not RDNA, 737 of i32 loop state), 260 branches, 779 phis and 34 shadow-compare samples inside loops that leave when `WaveAnyTrue` of the lanes says so. One wave of 32 per group and a few hundred groups: the time is a few long tiles (5 % active warps), not throughput, so fewer selects cut registers, not the tail. Not changed in the translator: the multiply switch (`VICTORY_RDNA_FLOAT`) and the select proof (`SHADER_HOT=32`) are measured above without a gain, and no harness outside the game was run.
- `VICTORY_HAIR_SHADOW=half` (that program every second present): +0.04 +-0.06 ms mean, p50 +0.18 +-0.12 (gq1, 60 pairs): removed. `VICTORY_COMPARE_LATE` (the compare recorded after the title's lists went to a dry card): -0.01 +-0.06, submit +0.10 +-0.06 (gq1): removed.
- `VICTORY_NATIVE_DRAW=1` again, with the shared allocators and the memory switches (same exe, no preload, 60 s each): gq1 p50 19.4 / p95 31.2 / mean 21.1 and gq1b (warm) 19.9 / 32.0 / 21.3, against gq0 (off) 19.4 / 27.9 / 20.1. Off.

## Write-combined blocks of 32 MiB: the driver's commit for the card's memory (30/11, night; probe outside the repo, RTX 4070 SUPER)

A standalone D3D12 probe (`<data dir>\probe-wc`, private bytes and a walk of the address space before and after each kind of object) says who makes the write-combined private blocks of gm2 (181 of 32 MiB, 4.6 GB committed; 49 of 64 MiB, 3.1 GB):

- **The driver charges commit for every byte it puts in the card's memory**, and again for the PC's memory it uses: committed default buffers (500 of 1 MiB: +504 MB private, 16 blocks of 32 MiB), placed default heaps (10 of 64 MiB: +642 MB, ten blocks of 64 MiB), upload and GPU-upload (BAR) buffers (1 byte for 1 byte, blocks of 32 MiB for buffers under a few MiB, own blocks from 8 MiB up). It is charged at creation (`CREATE_NOT_RESIDENT` the same) and `Evict` does not give it back. So the "unnamed" write-combined blocks are the mirror of our card allocations, not a second set of buffers: the blocks of 32 MiB are small card buffers and BAR windows, the blocks of 64 MiB our heaps of textures and of card copies.
- **Freed buffers do not give the driver's blocks back.** GPU-upload buffers (windows in card memory the CPU maps): 640 buffers of 0.25 to 3 MiB (905 MB) cost +1,131 MB; 3 of 4 freed left +508 MB (233 MB alive); all freed left +232 MB. Default buffers give theirs back (all freed: +8 MB). A churn of 6,000 windows with 900 MB alive: 1,326 MB committed (1.47 times); gm2 had 3,543 MB committed for 2,270 MB of windows (1.56 times). The same churn cut from our own 64 MiB GPU-upload blocks (best fit, empty blocks released): 1,027 MB (1.14 times), the card's own memory 126 MB more (the driver's kept part is only commit).
- Per object: a closed command list 0.2 MB in 32 MiB blocks (1,000: +222 MB); a command allocator nothing until recorded in; a pipeline 0.16 MB each in the 1 GiB reservations (1,000 tiny ones: +172 MB; gm2's 17,561 pipelines are then most of the 1.6 GB in three reservations); the 1M descriptor heap 31 MB; query heaps 0.1 to 0.4 MB each. Not worth a change under 300 MB: idle host lists (324 idle: 65 MB), the descriptor heap, query heaps.
- Process heap (1.5 GB in gm2): ours 1,299 MB of which 665 MB in 58 blocks of 1 MiB and more (251.6, 82.1, 61.0, 48.0 MB the biggest; not traced to a site), 329 MB in 30,937 blocks of 4 to 64 KiB, 53 MB in 434 blocks of 64 KiB to 1 MiB (the 421 MB in 3,249 blocks of the earlier run went with the allocator change). The rest, some 860 MB, is the runtime's and the driver's.

Switches tried:

- `VICTORY_BAR_POOL=1`: windows in card memory the CPU maps are cut from blocks of 64 MiB of GPU-upload memory (`pool::bar_buffer`). Expected 0.8 to 0.9 GB less commit (3,543 MB to some 2,600 MB), 0.1 to 0.3 GB more card memory. Run sm2 (diagnostics): 2,688 MB committed for 2,335 MB of windows, against 3,543 for 2,308 (gm2); -0.08 +-0.09 ms (gq1b): on in the launchers.
- `VICTORY_WINDOW_HOLDER`, `VICTORY_WINDOW_RETIRE`, `VICTORY_ROOT_CBV_BOUND` (windows served from the oldest that holds the ask, covered ones let go, root constant views asked for with 64 KiB): sm2 with all three 2,335 MB of windows against 2,308 (gm2), -0.18 +-0.09, +0.02 +-0.09 ms (gq1b): nothing, removed.

Not done: remaking the descriptor slots' views onto a longer window at their next refresh (a slot that shows a covered window keeps it, and a title that writes the same descriptor again asks the same range, which finds the same window), so old covered windows go only as the title lets its slots go.

### Ports from VIctory-Turing / VIctory-NVIDIA (30/11, night)

- turing1-1130-2056 (quick, 90 s, the launcher's defaults with `MAP_ONCE=1` and `UNIFORM_LOADS=1`, preloaded in 788 s): p50 22.3, p95 34.8, p99 55.9 ms, two freezes (284 and 514 ms, the longer a wait for a host pipeline), against gm3's 20.5 / 28.8 / 35.1 (two freezes) and no crash or new error kind. Void as a comparison: another session's `cargo build --release` ran through the whole measure (from 21:09, the card 81 % busy against a CPU short of threads). Its calmest 10 s were 21.1 / 30.2 / 35.6, so nothing says the two are a win: both were taken out again (VIctory-NVIDIA 59605c93 and c27a20ab have them). The second freeze is a cold pipeline after the translator changed.
- Left out on what we have measured: `BVH_MISS`, `RT_SKIP_DEAD` (all the programs they cut are 0.15 ms of the card a frame in ns8), `WAIT_SHARE`, `QUIET_WAITS`, `UAV_FOLD` (the waits they drop guard a read before a later write or cost nothing; `BARRIER_ELIDE` found 5 % needless), the light atlas as local waves (it mends a folded form we do not have; 0.03 ms a dispatch here).
- Taken: what `s_min`, `s_max`, `s_add_i32` and `s_sub_i32` leave in SCC, byte and halfword reads of constant buffers, the translator's two scans indexed once, alias layouts made again for another texture, the mono convolution of the audio DSP (its cost on the CPU not measured), a save version that cannot be removed, the end of a cancelled pending call.

## The preload, 30/11

- `victory shaders` said 220 + 3 of 25,985 containers did not translate. All translate now and validate, and make a host pipeline offline; none of them has run in the game. 195: a voxelisation geometry program, a geometry stage (`lower/geometry.rs`; the title made no pipeline with one in any run, 0 of 185,481 known). 5: the shadow-ray trace programs, whose structure's address is taken out of a view picked at an index (a second table after the strides by heap slot, entered only with `VICTORY_BVH_BUILDER=1`; ported from the v7900 fork, 027e367a and d1f883ec). 3: programs stored without their wrapper (XDAT kind 0x0c; same fork). 20: wave64 compute programs, by the wave-wide form; 13 of them run (a few groups each, inferred), 7 are left out unless `VICTORY_WIDE_HEAVY=1` (hair shadow masks, water volumetrics, decal heap defragmentation, two decal programs in groups of 512): the form on for all took 25 ms of the card a frame and left water dark.
- Where step 1 went: 44 GB of `.ttpf` texture tiles read to look for shaders; a quarter of every worker's time waiting for the virus scanner, which reads a new file when it is opened again (the translation just written was read back); a quarter in `descriptor_data`, which walked the whole program for each descriptor; a third in the decision diagrams of `structure.rs` (hash maps, now tables of numbers). Processor time of all shaders 603 -> 308 s, wall 147 -> 36 s beside other builds; with all in the cache 24 s and more -> 1.3 s. Every other program's DXIL is the one it was (52,172 lines of `translate --list` against the list before).
- Where step 2 went: 185,481 title pipelines are 149,279 host pipelines in 20,394 sets of shaders; 4,600 processes of 40 pipelines, each opening the device and reading 350 MB of book, cost half a second each. Direct3D keeps its cache for the driver in a database by program path (`%LOCALAPPDATA%\D3DSCache`, 7.8 GB for the player's exe) with one writer; killed processes leave a log that the next start recovers for 45 s. Two worker processes of eight threads now: the same 600 cold pipelines took 18.5 s in one process of 16 threads against 24.2 s in 16 of one (CPU 182 s against more; each beside other work, t10 and t11), and 97 % of it is the driver's compiler.
- What was made is remembered by the host pipeline's name (its DXIL, root signature and state) and the driver, not by the translator's source: a translator change costs the pipelines whose shaders it changed. Ctrl+C no longer marks the pipelines it interrupted as bad.
- **After the restart of 30/11 20:28** (memory 6200, UCLK = MEMCLK 3096 MHz by CPU-Z, FCLK 2067 by the owner; 6400 at 1:1 ended in a bugcheck 0x133 during a memory test, cause not proven; 6200 has not passed a full test). Same evening: Process Lasso uninstalled, the integrated GPU disabled in Windows, services and tasks of Windows off. Random lines: 256 MiB 101 to 80 ns, 1 GiB 108 to 91 ns (measured at 6400 1:1, not at 6200; one idle run before, three after).
- The executable of fin2v0 again (mem1, mem2, 60 s each, 22:07 and 22:10, a build beside both): p50 19.8 and 21.4, p95 30.0 and 32.5, p99 37.1 and 40.1 ms, 4,250 and 4,282 draws, against 22.5 / 35.9 / 45.7 with 4,767 draws at 18:36. The draws differ by 11 %, so how much is the memory is not known. Not 15 ms: mem1, the better run, is 19.8.

### 30/11, 23:00: eight logical processors, and where the late frames went (memory 6000 since the boot of 22:45)

- **Windows sees 8 logical processors, not 16** (`NumberOfLogicalProcessors` 8, `ThreadCount` 16; the counters list 8): SMT is off since the owner's BIOS change. The same executable as gm5 (byte for byte) reads p50 24.9 / p95 33.2 / p99 38.5 ms over 180 s (f60base, the benchmark save, no freeze, longest 48.9) against 19.0 / 28.8 / 37.5. The memory went from 6200 to 6000 in the same restart, so the two are not separated yet; the next run is with SMT on.
- f60trace (the same exe, 22.65 s of trace, other work of ours beside it): 13.5 of 24 ms of the critical path are threads that are ready and have no processor (56 %; 21 % in prof30a, with 16 logical processors, another build). The game takes 7.4 processors.
- The trace of hard faults in f60base (57 s, with the trace's own merge in it) has one hard fault of the game's. prof30a's late frames (over 31 ms, 37 of 534) lost 3.36 s, 1.07 s of it in page-ins under `host::copy_mapped` and 1.21 s in inflate of the streaming (reason not confirmed). gm5 had 15.7 GB of RAM available at its start, f60base 24.2: no freeze in f60base fits that, but memory pressure is not proven as the cause of gm5's four.
- `presentmon.csv` was not written (PresentMon did not record); xperf ran during a part of f60base; the measure of f60trace had other commands beside it. Frames over 16.7 ms by raw lines: gm5's last 1,500 frames 12.7 % at or under it.
- ng1 (`NULL_GPU` + `NULL_DRAWS` + `NULL_GPU_CS`, phases from 100 on, medians of phases of 1.2 s): mean 16.3, p50 15.0, p95 17.4, so the floor itself is over 16.7 at p95; its p99 (89) holds the switch of phase. The layer still took about 75 ms of CPU a frame in the one phase read.
- **SMT back on** (23:37, 16 logical processors, memory still 6000; random lines over 1 GiB 91.2 ns, 97.2 with the 8): f60smt, the same executable, 60 s: p50 18.4 / p95 30.9 / p99 34.4 / max 41.6 ms, no freeze, 23.4 GB available at its start. So the 24.9 of f60base is SMT's, with the memory the same. Against gm5 (6200, 15.7 GB available): p50 -0.6, p95 +2.1, p99 -3.1; one run each.
- **The flicker is back** (right 38 % of the picture, `pops.py --from-x 0.62`, bad of 1000 distinct frames): 0.2 to 0.5 in the runs of 30/11 10:39 to 10:52 (p0ab2 to p0ab4), 12.8 in flk1-1130-2346 and 6.6 in flk2-1130-2350 (quick ab build of HEAD, memory 6000, 16 threads, `PAIRED_LANES` 0 by the launcher). Palms, hedge, pot plants and ground markings go for a frame. flk2 (EARLY_SIGNAL and SENDS_BEHIND alone, 50 phases of 2 s, whole picture, over 0.5 s after a flip): EARLY_SIGNAL 57 bad against 40 without, SENDS_BEHIND not worse, and 40 bad with neither: the cause is something else, among what came after 4f1faa24. flk1 (14 switches at once) is confounded (EARLY_SIGNAL and SENDS_BEHIND were nearly always on together) and proves nothing of SENDS_BEHIND.
- f60tr16-1130-2342 (shipped exe, 16 threads, 6000): p50 19.8, p95 30.8, p99 34.7, with a 15 s trace in it. In 15 s: median interval 19.96 ms, long frames over 24.95. Of the 60 frames' 20 ms: running 10.7, ready without a processor 6.6, waiting 2.7. In the 81 long frames the excess (754 ms) is running 379, waiting 234, ready 142; of the waiting 191 is the relay's wait for the card's fence (`relay_worker`). PresentMon (a copy of it in `tools/fps60`) ran and wrote no file under gsudo; not looked into.
- **The flicker, what it is (1/12, 00:00 to 01:00; video runs of one to two minutes, right 38 % of the picture, "real" = `pops.py` score over 450, the pops under 400 are the character's arm).** Foliage, hair, pot plants and ground markings vanish for a frame. It is not the binary: the 10:57 executable of 30/11 (0.2 to 0.5 of 1000 then) gives 7 real in 62 s now (flx0), the 12:35 one 2 (flx1), the 18:09 and 21:44 ones 7 and 7 (flb2, flb1), the shipped 4 (flb0); a race with timing. What changed since the old zero is not shown; the memory (1:2 to 1:1, 6000) and the SMT changes of the same evening are the suspects.
  - 23 switches off at once: 0 real (flg0, 62 s). G1 off (COMPARE_HOT, DECLARE_LEARNED, MARKS, PLACED_BEHIND, LAND_NEWER, EARLY_SIGNAL): 0 real (flh1). The other 17 off with G1 on: 367 real (flh2, an amplifier).
  - In the amplifier, 25 s each, real: COMPARE_HOT off 250, DECLARE_LEARNED off 259, MARKS off 54, PLACED_BEHIND off 147, LAND_NEWER off 174, **EARLY_SIGNAL off 0** (flj0 to flj5). EARLY_SIGNAL off alone in the shipped set is not enough: 1 in 62 s (flc1) and 5 in 92 s (flk3). EARLY_SIGNAL and MARKS off: 0 in 90 s (flm1), with PLACED_BEHIND off too 1 in 90 s (flm2). So 1 in 180 s is left, as the one of two minutes known before.
  - Cost (one run each, no video, 60 s): shipped 19.5 / 32.2 / 35.7 (p50/p95/p99 ms, f60e1), EARLY_SIGNAL=0 19.7 / 34.4 / 37.5 (f60e0), EARLY_SIGNAL=0 and MARKS=0 21.2 / 33.5 / 37.8 (f60em). Both are 0 in the three launchers until the holes are found.
  - Not shown: FILL_BATCH, BAR_POOL and LIST_HIGH off (flc0), LOD_SCALE=1 (flc2, worse), EARLY_SIGNAL off (flc1) leave it. A 14-switch factorial (flk1) pointed at SENDS_BEHIND and TABLE_ENTRY_ONCE; flk2 and the amplifier do not support it.
- **Code fronts of the night (agents, nothing measured unless said):** title's volume: no lever past 1 ms that is not LOD, the smaller ones measured before; guards: no structural change past 1 ms (tl30: 4.9 ms of lock waits a frame summed over threads), the counters of page faults and protection calls are on branch `claude/w60-guards`; list threads' locks: 12.6 % of their samples (about 9.7 ms of CPU a frame in all), below the bar. Branch `claude/w60-pace` (VICTORY_PACE) and `claude/w60-relay` (VICTORY_TELL_FIRST), in flk3 (28 pairs of 2 s, with video and `EARLY_SIGNAL=0`): PACE p95 +0.16 +-0.33, TELL_FIRST p95 -0.68 +-0.33: nothing to keep yet.
- The process keeps 14 of the 16 logical processors busy on this street (211 s of samples in a 15 s trace, f60tr16): the title 45.8 % of it, our list threads 29.3, wide 6.9, submit 5.2. This is a limit nobody's wall time slope shows: a frame is 7 ms of 33 ready without a processor in prof30a, 6.6 of 20 here.
- **Where 60 stands (1/12, 01:15 to 01:30, 16 threads, memory 6000).** Ceilings of 20 s phases in one run (f60cel-1201-0115, quick `ab`, `EARLY_SIGNAL=0 MARKS=0`, interval 8.333, 4 to 5 settled phases each, from about 100 s to 400 s into the run): as it is p50 20.3 / p95 25.4 / p99 29.8 ms; `NULL_GPU` (no draw or indirect on the card) 18.6 / 21.4 / 25.1; `NULL_DRAWS` (none of our draws) 14.7 / 17.7 / 19.5; both 14.8 / 17.6 / 19.7. So the card is worth 1.7 ms of p50 and 4.0 of p95, the draw path's CPU (on top) 3.9 and 3.8, and with neither p95 is still 1.0 ms over 16.7 while the layer keeps 120 ms of CPU a frame (ours 43, list 24, submit 10, wide 12, rest 114 to 120 is the title's). (Wrong, see the correction below: at the 60 Hz clock the frame without draws holds it.) Phases with draws of the first 60 s are left out; the same build's windows at 75 to 135 s read p95 30 to 33 (f60i8 31.1, f60i16 30.3), which is not separated from its causes (the build was `quick` with `ab`, the window later, and a phase's first second is left out): do not compare an in-run level with those.
- The frame interval is not the cause (8.333 against 16.667, 60 s each, the same switches: p50 20.6 and 20.2, p95 31.1 and 30.3). Shipped with EARLY_SIGNAL and MARKS on at 8.333: 17.9 / 29.3 / 33.1 (f60i8e).
- `VICTORY_MARKS=2` (branch `claude/w61-marks`, pages kept for the title's newer dwords noted): 8 real in 180 s (flq2, flq3), `MARKS=1` 5 in 90 s (flq1), EARLY_SIGNAL=0 both: not a fix. `EARLY_SIGNAL=3` and `4` (branch `claude/w61-early`): amplified with MARKS=0 3 and 1 real in 25 s against 4 at 1 (level 4 costs p50 13 ms): not proven. The amplifier's counts do not carry from one build to another (flj2 54 against flp1 4).
- **Correction to "Where 60 stands", and the measured cut (1/12, 01:33; f60cut-1201-0133, quick `ab`, 20 s phases, 16.667 interval, `EARLY_SIGNAL=0 MARKS=0`).** With none of our draws the frame holds the 60 Hz clock: p50 16.7, p95 17.0 to 17.1, p99 17.1 to 17.2 in nearly every phase (worst 20.4). So the title and the rest of the layer do fit 60, and the sentence above that no change of the draw path alone reaches it is wrong: the 17.7 was the uncapped frame's p95 and the clock takes it. The gap to 60 is the draw path (list threads, submit, card) alone: as it is 20.2 to 20.9 p50, 25.6 to 26.1 p95, 30.5 to 31.4 p99 (phases 4, 8, 12, 16). Cut of the title's own content (NUMBERS1 = LOD 0.15, the foliage class 0.02, cascades 2; draws 4,200 to 4,850 down to 3,200 to 3,850): p50 18.1, 18.3, 19.2, 19.7, p95 23.0, 22.9, 25.2, 25.5 (phases 5, 9, 13, 17; its gain falls through the run while the draws rise), so -1 to -3 ms and not 60. About 1.9 us of frame a draw: 60 needs some 2,000 draws fewer, or the cost of a draw nearly halved. No picture of the cut was taken.
- `MIMALLOC_PURGE_DELAY=-1` (the allocator never gives pages back; one run each, release, 45 s, EARLY_SIGNAL=0 MARKS=0, counters over 25 s): demand-zero faults of the PC 9,700 to 4,700 a second, transition faults 11,100 and 11,900, p50 20.4 and 20.3, p95 33.1 and 30.2 (pfa, pfb; a pair of runs is worth +-1 ms p50 and 3 p95): half of the faults of first touch are the allocator's, and the frame does not move. Off.

### 1/12, morning: what made one frame in four long, and what is left

All of it on the benchmark street, `quick` `ab` builds unless said, 16 threads, memory 6000, `EARLY_SIGNAL=1 MARKS=1` unless said. One run each; a 2 s phase A/B inside a run unless said.

- **The frames were in two heaps, not spread.** Frame times of f60smt, f60e1, f60i8e, gm5 (the shipped set) in 1 ms steps: one heap at 14 to 21 ms, nearly nothing at 22 to 24, one at 25 to 33 ms, one to four frames apart. So p95 was the second heap. In f60tr16 (4 s of it, 27 long frames of 28.5 ms against 127 of 19.1) the submitting thread stood 9.7 ms more in the long ones, and 0.00 in the others: 7.1 in `relay_wait` at `submit_cut` (title memory read), 2.6 in `settle` for `card_results_low`.
- **Dead end on the way:** 14 % of the process's samples of that trace are in ntoskrnl, but about 45 % of those are the trace's own stack walks (`RtlVirtualUnwind2`, frame chains); not a lead.
- **Who waits (g3names-1201-0930, names of the waits now in `ab` builds too):** about 55 to 65 waits of 14 ms in 5 s, nearly all for a fill of 240 bytes (0xf0) at one address, then 0xd60 and 0x230 bytes: constants the title copies out of its ring into a fixed buffer and reads as a constant buffer in the same list (g4census). Refused for the card as "a step behind a placed copy needs its source or destination in the same list". The diagnostics build does not show it (g1diag, 47 ms a frame, none).
- **`VICTORY_PLACED_FORWARD`** (off): such a fill takes the bytes from the copy's source. **`VICTORY_RESULTS_RING`** (off): the compare's results go around their area, not settled each time half is taken. g2ring (RING alone, 66 phases): mean +0.09 +-0.06, nothing. g5fwd (77 phases, both in the factorial): FORWARD mean -0.70 +-0.13, p90 -3.87 +-0.50; RING p90 -2.18 +-0.71; none 21.94 / p95 31.17, FORWARD 21.04 / 29.88, both 21.13 / **25.00**. g6both (both on, no A/B, 60 s): p50 20.4, p95 27.1, p99 35.8, one heap, 2,200 fills forwarded in 5 s. With `EARLY_SIGNAL=0 MARKS=0` (gy3, 78 phases, video running): FORWARD p90 -0.37 +-0.22, RING -0.49 +-0.31, `EARLY_SIGNAL` p90 -2.42 +-0.42: the two heaps come with `MARKS` and `EARLY_SIGNAL`.
- **`VICTORY_LATE_WAIT_LISTS=1024` breaks the picture** (gv1: no hair, no plants, red lights, 162 vanishings in 92 s). The frame numbers of g7burn and g8tr, which had it, are void as levels: their slopes (g7burn: `BURN_CARD` +0.42, `BURN_LIST` +2.61 +-0.17 for 22 ms of CPU, `BURN_SUBMIT` +0.17) are only a hint that CPU, not the card, holds the frame.
- **The flicker is in every set measured with video** (right part of the picture, real = score over 450): nothing of today on, `EARLY_SIGNAL=0 MARKS=0` gw5 1 in 25 s; FORWARD gw1 3; RING gw2 5; both gw6 6; `EARLY_SIGNAL=1 MARKS=1` with FORWARD gw3 2, with both gw4 6 (25 s each). gy2 (118 s, both on, factorial): 20, no switch of `DECLARE_LEARNED`, `PLACED_BEHIND`, `LAND_NEWER`, `COMPARE_HOT`, `SENDS_BEHIND` tells. gy3: 25 in 118 s; FORWARD 22 bad against 13 without (not settled), RING 16 against 19, `EARLY_SIGNAL` 19 against 16. gz1 (those four off, 108 s): 9; gz2 (`DECLARE_LEARNED` and `COMPARE_HOT` on): 10. So the zero of flm1 and flh1 was not the end of it, and no switch is the cause: each only moves the timing. gy1 (215 s) has no video: the recorder takes 120 s at most.
- gy1 (125 phases): `DECLARE_LEARNED` -0.69 +-0.07, `SENDS_BEHIND` -0.66 +-0.27, the other three nothing.
- **The flicker, by exclusion and then by the project's own check (same morning).** `VICTORY_LATE_WAIT=0` (every submission waited for, 14 fps, orc1): 0 in 1,559 frames where the rate of the others would give 5. So it is a race of the submissions in the air. `CARD_ALL=1 WINDOWS_OWN=1` (two1, 15 in 108 s) and `CARD_ALL=1` (two2, 16): not copies with one side. `RELAY_COPY=0` (orc2, 6 of 4,110 frames) and `RELAY=1` (orc3, 6 of 2,999): seen in both, looked at: palms, hedge and pot plants; so not the torn fetches of `torn.rs` alone.
- **`VICTORY_UPCOPY_CHECK=1` (upc1-1201-1051, `quick` `ab`, 27 fps, 11 vanishings in 72 s)**: "older values sent up" 8 to 19 times a second, nearly all to two buffers, 0x3f48 bytes (words that look like a bit mask) and 0xfd4 bytes beside it, declared as written and fetched 1 frame ago; rarely one of 0xbf400. The addresses change from run to run. The check turns the echo path (`VICTORY_LAND_ECHO`) and the recording behind off, so its counts are not those of a normal run. Also 301 refreshes through one copy of memory a flight may write through another.
- `SEND_CHANGED=1` (snd1, 15 in 108 s) and with `FETCH_CHECK=1` (snd2, 15): not it, and slower (p95 47). The "older values" of upc1 for the two small buffers count whole pages of a merge of which only runs go up, so they are not evidence. Left of upc1: refreshes through one copy of memory flights write through another.
- **One piece of title memory, two host copies (crw1-1201-1102, `VICTORY_CROSS_WATCH=1`, 14 vanishings in 72 s).** Refreshes of a copy that take other bytes of a range a flight in the air may write through *another* copy of it, in 5 s: the 256 KiB copy against small ones inside it (0x8000 bytes: 99 to 216 times, 1,300 to 27,000 words from zero, 2,900 to 11,000 to zero; counters of 0x20 bytes: 33 to 186 times each), three more ranges of 0x40000, 0x40000 and 0x3c0000 bytes from their copies (0x2490 bytes 184 to 214 times; 0xf0 bytes, the constants of the waits above, and 0x120, 0xd0; 0x1910 bytes three times over, some 2,500 words to zero). The card writes the small copy, the landing puts it in title memory, a refresh takes it into the big one and the card reads that: the bytes are an earlier flight's, or one's in the middle. On the console it is one memory. Not proven yet that a vanishing comes from it.
- The big copies of crw1 are windows of ours (256 KiB, outside buffers), not buffers of the title: copying the ranges between copies on the card did nothing because no outer buffer exists (als1, 17 in 108 s, no range copied; taken out), and no ask begins in a buffer and goes past its end (crw2, crw3: none counted), so `VICTORY_ROUND_INSIDE` answers nothing. The windows are refreshed whole for asks without a length, over buffers that have copies of their own; whether a shader reads those bytes there is not known.
- **What raises the flicker (video, 108 to 118 s each).** Stages of the late wait: `LATE_WAIT=1 RELAY=0` (lws1) 1 in 1,863 frames, `=2` (lws2) 0 in 1,852 (some 6 expected): with the present waiting for everything it is gone, so it needs frames in the air together. `LATE_WAIT_LISTS=128` 15, `=448` 12 (picture whole): not the count of lists. Today's launcher (cmpA) 10 in 4,730 frames; `EARLY_SIGNAL MARKS PLACED_FORWARD RESULTS_RING` all on (cmpB) **105 in 4,914** (the owner saw it on the screen). fct2 (the four in 2 s phases, 29 in 4,091 frames), per 1,000 frames on and off: `EARLY_SIGNAL` 10.7 / 3.4, `PLACED_FORWARD` 10.4 / 3.8, `RESULTS_RING` 11.2 / 3.6 (only with `EARLY_SIGNAL`: 19.2 against 3.6), `MARKS` 7.4 / 6.8. So `PLACED_FORWARD` and `RESULTS_RING` stay off until the cause is found. (fct1 is void: `VICTORY_AB=1` ran no phases.)
- `VICTORY_PRESENT_HOLD` (probe, `ab` builds) over the four switches of cmpB: `1` (the card has run everything at each present) 5 in 2,059 frames (hold1), `2` (landed too) 7 in 2,110 (hold2), against 105 in 4,914 without. So what the four add needs two frames on the card at once; the launcher's own rate (2 to 3 in 1,000) does not go with it and is inside one frame. Both runs are 60 s: the counts are small.
- **What is lost, as the card counts it** (`VICTORY_DIP_WATCH=<file>`, `ab` builds: a pipeline statistics query a list, one line a list a frame; dipb-1201-1157, video 5 vanishings of which 3 large, offset of the video to the log 54.85 s). In each large one the same list (16 pipelines, mesh shaders) has the **same mesh shader groups and primitives** as its neighbours (69,120 / 69,632 / 69,248) and 10 to 15 % fewer primitives past the clipper (58,606 / 51,492 / 58,590) and pixels (557 k / 475 k / 558 k), and the passes behind it draw what it uncovered. So culling, lists and indirect arguments are right; what the mesh shader reads (constants or transforms) is wrong in one draw or a few, for one frame. Everything looked for in the visibility lists before this was the wrong place.
- The same file shows a dip of small lists every 5.0 s exactly (the periodic lines of the log make one long frame); it is the small class of pops (score about 290).
- **The cause of the flicker (dipe-1201-1207, `VICTORY_DIP_DRAWS`: each mesh draw of two pipelines counted alone, with the ranges it reads as the title had them when recorded, when submitted, and as the card read them; 543 bad draws of 77,000).** The vegetation's draw reads a list of visible instances the card made (an append buffer in the title's per-frame ring) and group counts the card made. In every bad draw the group count is right (as its neighbours') and the list is the right one **begun 1, 2 or 4 entries in**, behind entries of an earlier use of the same memory: the append counter did not stand at 0. The title's CPU writes that 0 for each frame; what stands there instead is an earlier flight's count. Title memory changes under it: between the recording and the submission, title memory of these ranges changed for 5.6 % of the card-side ranges (46,106 of 814,927), to bytes that look like an earlier frame's results: **a landing wrote an earlier flight's results over ring memory the title has given to the new frame.** A zero written over a zero looks untouched, so the landing cannot tell. It needs the title to be told (fence, mark) before the landing, which is what `EARLY_SIGNAL` does and what more overlap (`PLACED_FORWARD`, `RESULTS_RING`) makes more frequent.
- Corrections to the entry above, from the card's own words (dipu to dipz): the per-draw counters are cleared by the title's own dispatch at the head of each culling list, and stand at 0 after it in 43,362 of 43,362 samples; no send of ours goes over the instance lists between culling and draw (0 of 290 bad draws). The landings do write into that memory after the title reused it (34 % of the arrays with `EARLY_SIGNAL=1`, 10 ranges in 43,252 with 0), but the clear takes that away. A bad draw's list still begins 1 to 6 entries in: something counted that draw's counter up without writing its list. What is left is the input of the culling (records the title's CPU writes).
- **`WC_NO_BACK=1 WC_NO_BACK_MIN_KB=1024` takes the added flicker away** (wcn1-1201-1256: EARLY_SIGNAL, MARKS, PLACED_FORWARD, RESULTS_RING all on, 9 in 2,756 frames; without it 105 in 4,914 and, in 60 s runs of the probes, 36 to 330): what shaders write in the title's 32-bit graphics heap (182 MB, its ring of per-frame memory) stays on the card, so no landing puts an earlier frame's results over memory the title has given to the new frame. p95 30.5: not a gain of time here.
- Around it: with `EARLY_SIGNAL=0`, MARKS=0 and the same (wcn2) 6 in 2,705 frames; `WC_NO_BACK_MIN_KB=64` (wcn3) loses the plants for good (115 counted, the pot and the palm empty on the screenshot; 20.2 ms p50 is of a scene without them): void. What copies of 64 KiB to 1 MiB write is read through other copies of the same memory, by title memory.
- Not barriers: `VICTORY_BARRIERS=full` over the four switches (barf) 80 in 2,999; with every joined, batched or precise barrier off (barp, 46.7 ms a frame) 238 in 1,266. The probes themselves raise the count (a pipeline statistics query a list: wcd2 372 in 2,343 even with `WC_NO_BACK`), so a run with a probe is not a count.
- **The mechanism, from the culling's own program** (read outside the tree): it adds 1 to the instance count of a 20-byte argument record in the title's ring and takes the old value as the place in the list; a mesh draw's record is never drawn from, so no one declares it: it is written through a view of the whole 182 MB heap. The title's CPU writes the record with a count of 0 each time it uses that memory again. If the card's count of the earlier use stays (the zero equals what was sent last, or a landing puts the old count over it), the list begins at the old count. Two faults meet: a landing over memory the title has given out again, and a page that goes up whole between two submissions over what the card wrote in it since.
- The fix tried next, `VICTORY_SEND_ONCE` (with `WC_NO_BACK` for that heap): nothing is landed there; a page goes up whole at its first refresh of a frame (all earlier frames' work is before it on the queue) and only with the dwords the title changed at later ones.
- `SEND_ONCE`: first form (whole page once a frame) 90 in 2,900 frames and the plants gone (so1: the title is a frame ahead of the line, its zeros for the next frame were the same bytes and did not go); with what is owed sent at the frame's end (so2) 9 in 2,885, as `WC_NO_BACK` alone, for 6,000 pages (25 MB) a frame more. The remaining 2 to 3 in 1,000 are not that.
- **`WC_NO_BACK` is not a fix**: the pictures of so2 show hair and plants gone for whole stretches (both neighbours of a counted vanishing lack them), which a count of one-frame vanishings does not see. The count alone is no verdict; the neighbours are looked at from here on.
- `absent.py` (tools/fps60): video frames in which the ferns at the right or the pot's plants are not there at all, longer stretches included. Ferns: today's launcher (cmpA) 12 of 6,480 in 10 times; the four switches (cmpB) 1,361 of 6,480 (21 %); with `WC_NO_BACK` (wcn1) 35 of 3,600, longest 12; `WC_NO_BACK` and `EARLY_SIGNAL=0` (wcn2) 9 of 3,600. All shortcuts of the declared writes and the landing off at once over today's set (ex1: COMPARE_HOT, DECLARE_LEARNED, LAND_NEWER, LAND_TAKEN, LAND_ECHO, DECLARE_ACROSS_LISTS, REFRESH_MEMO, REFRESH_SET, MEMORY_FRESH, EXACT_SWEEP_RARE, NOTE_FAST, MEMORY_LAND_SENT, REMAP_LAND_LATER, STEPS_SPLIT_REFRESH) 29 of 6,480 in 20 times: none of them is the cause.
- Where `LAND_NEWER` keeps the title's dwords in today's set (kw1, `VICTORY_KEPT_WHERE=1`): 240,000 in 5 s, all in 3 or 4 pages of two small tables the card and the CPU (or two copies) both write; none in the ring. So with `EARLY_SIGNAL=0` nothing of the ring is given out again before its landing; the launcher's own vanishings are something else than the added ones.
- The launcher's own vanishings come by time and not by frame: some 10 in 108 s at 25 fps (rl0, `RELAY=0 LATE_WAIT=3`, 10), 32 (ph2, everything landed at each present, 11), 41 (ex1, 20) and 43 (cmpA 10, fct1 12); `SWEEP=0` (sw0) 18. None in 108 s at `LATE_WAIT=1` and `2`, where the line's thread (async submit) is off as well.
- **The launcher's own vanishings come from `VICTORY_THIN`** (the title's calls written down and translated by our threads later): `THIN=0` alone (th1) 0 of 3,076 frames, ferns absent 0 of 6,480; with the other late parts off too (th0) 0 and 0. Some 10 were expected in each. `ASYNC_SUBMIT=0` (as0) 12. At a cost: 35.7 ms p50 against 22 to 23.
- `THIN_THREADS=1` (tt1) 0 of 1,794 frames, ferns absent 0 (61.6 ms p50).
- `THIN_THREADS=2` (tt2) 0 of 3,166, ferns absent 0 (34.8 ms p50); `SUBMIT_DEPTH=1 SUBMIT_FRAMES=0` with the six threads (sd1) 11 of 4,233, ferns absent 24 in 12 times. So it comes with many translating threads, not with how far the title is ahead of the line.
- Joining is not it (jn0, every JOIN_* off: 14, ferns absent 32 in 15 times). `THIN_THREADS=3` (tt3) 0 of 3,821 frames at 28.8 ms p50, ferns absent 0. So 1, 2 and 3 translating threads: none; 6: some 10 in 108 s, at any frame rate from 25 to 43.
- `VICTORY_DIP_RECORDS=1` (rec1, rcc2, today's set): the culling's per-draw structures are the title's on the card (2 bad of 2.5 million). Counts stand above 0 before the culling in the same draws of the same lists every frame (an earlier culling of the frame, inferred), so that says nothing of the fault. Queries on every mesh draw (allm1): 108 ms a frame and no vanishing.
- `PRETAKE=0 PRETAKE_PIECES=0` (pt0): 10, ferns absent 15 in 12 times. Not it.
- `LATE_WAIT_LISTS=1` (lw1, a flight at a time): 1 of 2,415 frames, ferns absent 7 in 2 times, 45.4 ms p50. Overlap of flights makes it more frequent; it is not needed for it.
- Six list threads with 600 us burnt per recording (bl1, 36.8 ms): 0. **`THIN_AFTER=1` (new: a recording is translated only once it is submitted; ta1): 0 of 4,536 frames, ferns absent 0 of 6,480, 25.4 ms p50** against 22 to 23 ms and some 10 vanishings. So what a translation before the submission reads is not yet what the title writes for the list; the threads have to be ahead of the title for it. What it is that is read too early (constants, descriptors, arguments) is not found yet.
- `THIN_AFTER=1` with the four switches of the fast set (ta2): 437 of 6,480 absent, 21.8 ms: it does not mend that flicker (1,361 without it). With `THIN_THREADS=8` and the launcher's set (ta3): ferns absent 0, 25.0 ms; the owner saw the beard gone in the last run and all else steady, and the pot's place read absent 4,141 of 6,479 there.
- `VICTORY_THIN_LOOKED=1` (lk1, lk2): **the title writes descriptor records again between the translation of a list and its submission**: 79 lists a second in the world (2,650 records a second) were translated with records that are others when the submission comes to the line; the same few table slots frame after frame (a constant buffer's address, also whole views), so a draw was given another draw's constants or buffers. That is what `THIN_AFTER` mends and what few list threads hide (they are never ahead of the title). Mend that keeps the early translation: look at the records again once submitted and translate anew the two lists a frame that changed (`VICTORY_THIN_VERIFY`).
- **`VICTORY_THIN_VERIFY=1`** (vf3, launcher's set with EARLY_SIGNAL=0 MARKS=0): **0 of 4,546 frames, ferns absent 0 of 6,480, the beard there throughout, 24.3 ms p50 / 35.2 p95** (pt0, the same evening without it: 10, 22.9 / 33.2). On in the launchers. The first form told the line with a recording's lock held and stood still in loading (vf1). vf2 is void: the owner played in it. The 8 threads of ta3 (beard gone for 40 s) were not run again.
- `VICTORY_THIN_AFTER`, `VICTORY_THIN_LOOKED`, `SEND_ONCE`, `ROUND_INSIDE`, `PRESENT_HOLD`, `CROSS_WATCH`, `KEPT_WHERE` and the `DIP_*` probes are taken out of the tree; the patch that has them is `<data dir>\patches\flicker-probes-1201.patch`.
- The player's build (PGO, plv1-1201-1529, the launcher's set): **0 of 4,701 frames, ferns absent 0 of 6,479, beard there, 23.6 ms p50 / 34.8 p95**, one WARN. It is in `target/release` (the one before: `victory-prev.exe`).
- With `THIN_VERIFY` on, `PLACED_FORWARD` and `RESULTS_RING` (EARLY_SIGNAL=0 MARKS=0; fr1): 0 of 4,749, ferns absent 0, 23.3 / 34.8 ms: the flicker counted against them before was this one. fw1 (the four and WC_NO_BACK) ended at 54 s.
- fw1 ended in the title's own code (a store through a number it had read): with `WC_NO_BACK` results the title reads do not come back. `WC_NO_BACK` is not a way to the fast set. What `EARLY_SIGNAL` is worth with the flicker of the descriptors mended: 21.8 / 29.6 ms (ta2) against 25.4 / 35.1 (ta1). Next: the fast set's own flicker (437 of 6,480). Hypothesis, not tested: the title writes a zero over a zero it finds in its own memory while the card's side still holds an earlier flight's count that has not landed; the refresh compares, finds no change and sends nothing.

## Comparison with the mandy project (30/11, moved from a review file)

- `VICTORY_SCRATCH_BAR_MB=1024`: the live diagnostic logged 9.2 MB a frame of scratch on the card against 0.1 MB in upload memory, the saving the other project published.
- The other project's change of an indirect terrain-mesh dispatch from (X,0,0) to (X,1,1) was not adopted: the retained trace has 166 mesh samples and none with X positive and Y or Z zero, so nothing shows the indirect producer needs it.
- Its offline-translation runtime had not shown a world frame; its own report is 16 to 18 rendered FPS on a Ryzen 7600X with an RTX 4060 Ti at about 10,500 draws a frame, not comparable with this PC.
- The facts of the title read from a folder of the user's and not from the source (safe3-1201-1632, the player's build, PGO): 24.2 / 34.9 / 39.1 ms, no WARN, beard there, ferns absent **1** frame of 6,480. The whole preload made the same 12,124 pipelines (0 new). Over the runs with `THIN_VERIFY` (vf3, plv1, fr1, safe3) that is 1 vanishing frame in some 25,000: not zero yet, 10 to 12 in 6,480 before. Without an answer on the licence (the store says offline) the title runs the same (lic1).
- The panel's options in the game (1/12, quick `ab` builds): borderless on a 3440x1440 screen stretches the 16:9 picture (pan1); `VICTORY_KEEP_ASPECT=1` shows it 2560x1440 with a black window behind (pan4, pan5). `DXGI_SCALING_ASPECT_RATIO_STRETCH` is refused for a window's swap chain (pan2: no swap chain, 11,295 times). A black window that owns the game's is taken for the process's main window by the capture (pan3): it follows by z-order instead.
- Frame generation (`VICTORY_FRAME_GEN=1`): 1.00 shown per rendered in pan3 and pan4, where the game's window did not have the focus, 2.00 in pan5, where it had. `VICTORY_PRESENT_BEHIND=0` changed nothing (pan4). That the focus is what decides is inferred from those three runs.
- Series X, 3440x1440, DLSS Performance through Streamline (pan6-1201-1801): the picture is right and 21:9, 47.1 / 77.9 / 91.1 ms, some 6,200 draws a frame. Streamline said it saw no present: the panel sets `VICTORY_STREAMLINE_PRESENT=1` there now, not run yet.

## The judge is PresentMon, and the card is the wall (1/12, evening)

All with PresentMon 2.6 (`<data dir>\tools\presentmon`, run through `fps60\pmq.sh`), the player's settings, quick `ab` builds unless said, on the benchmark street.

- **The frame meter of the layer is not the screen.** It stamps when the submitting thread reaches the present: lag-one autocorrelation of its intervals -0.44 to -0.64 (a long one followed by a short one). PresentMon on the player's PGO build (pmw1): presents 22.1 ms mean, p95 31.0; on the screen p95 31.2, quantised by the desktop's composition at 6.25 ms ("Composed: Flip"); the card busy 20.8 ms mean, p95 21.9, steady.
- **Composition was the stutter.** `OverlayTestMode=5` (no planes of the hardware's) on this PC, so a window of the picture's shape is always composed by the desktop, up to two refreshes after the card is done (card end to the screen mean 6.0, p95 13.3 ms). `VICTORY_SCREEN_SWAP=1` (a swap chain of the monitor's size, the picture scaled into it): "Hardware: Independent Flip", on the screen p95 31.3 to 26.5 ms, Present to screen 15.0 to 8.5 ms, animation error p95 12.3 to 9.1 (gfs1 against gsc1). On in the launcher.
- **The card is busy 20.1 to 20.8 ms a frame and idle 0.03 ms between frames** (gtr1: the direct queue runs packets 93 % of the time). With the flip direct, frame = card: `EARLY_SIGNAL=1` (ges1) and `SUBMIT_FRAMES` 2 and 3 (gsf2, gsf3) change nothing now.
- **Of what the card's 21 ms are made** (6 s phases, PresentMon's GPU busy, regression with bootstrap over phases; sd of a phase 0.1 ms): the title's draws 9.4 ms, its dispatches 3.5, the rest 8.1 with neither (gnull1, gceil1). Of that rest: our compares 1.74 (gcmp1; 1.46 with the draws on, gcmp3), DLSS 0.80, the indirect argument passes 0.52, the twins' copies 0.16, the title's copies 0.23, clears 0.09, pipeline sets 0.15, root arguments 0, our sends' copies 0 (gdec2 to gdec9, gcmp2); some 4 ms not named. Barriers: UAV and buffer ones 1.72, transitions between read states 0.31, those to and from targets 0.91 (gtra1, all of them left out: a bound, not a way). One empty `ExecuteCommandLists` and signal more 0.01 each (BURN_ECL).
- Causal slopes (gburn1): 1 ms of card more is +0.8 ms of frame; 55 ms of list threads' CPU more is +4 ms.
- The critical path of a frame (gprof1, `critpath2.py`: the walk leaves a helper thread that held a lock it woke from a timer): the title's threads running 6.0 ms, ready without a core 1.9, sleeping in their own job waits 1.5 and gaps the walk cannot follow 5.0; the relay's wait for the card 1.5; ours running 3.9. The list threads take 50 of 117 s of the process's CPU (64 % of it ours, 15 % the driver), a quarter of it locks and reference counts.
- **Where 60 stands:** 16.7 ms at p95 wants the card under 15 ms busy and steady. Named cuts of the card add to about 5 ms (compares, the barriers' bound, the argument passes); with all of them it would be near 16 ms mean, so not 16.7 at p95 without less work on the card.

- **Night of 2/12, PresentMon, single runs of 65 s, screen-size swap chain (exe of claude/restructure).** Card busy mean / display p95: off (rsc-u0c) 19.50 / 25.5; `SHADER_UNIFORM_CB=1` 19.52 / 26.4 (u1b had 20.32 against u0b 20.72: noise); `=2` 20.77 / 30.4 (u2b); `BVH_ONE_ARENA` + `BVH_FAST_MEM` 19.55 / 31.3 (ar1202-on): the arena fast path takes no card time off raster work; `ASYNC_COMPUTE=1` 21.17 / 27.2, presents 23.7 mean (ac1202-on): worse; `LOD_SCALE=0.3` 18.44 / 23.9 (lod03): -1.1 ms of card, the only gain; the same with the title settings particle shadows 0, soft shadows 0, vehicle LOD bias -0.5, decal quality 1 (cut1) 18.85 / 24.0: those four take nothing off.
- `STORE_MARKS_USE` in-run (rs12020041-mk, 30 phases): card +0.11 [-0.19, +0.42], frame +0.26: no gain; its miss line was written 10,187 times.
- Per-command card time (lite1202b, quick-diag): 15.7 ms in 1,365 kinds, no command over 1 ms a frame (the largest 0.98, a compute); indirect 8.2 ms in 4,244, dispatches 5.2 in 1,302. 944 waits for every earlier shader write a frame from the title's barrier groups, 1,316 barrier calls.
- One-record ExecuteIndirect costs the card nothing over a direct call (a standalone probe, 4,000 tiny mesh draws: 31.7 against 30.7 us; compute 176 against 177 us). One execution of many records with a root constant in each is 2.7 to 4.8 times slower. Merging the title's executions takes no card time off.
- Display p95 is about card busy plus 5 ms. 60 at p95 needs the card near 13 ms, 5 to 6 ms under the best run of the night.
- **The card is not the only wall (2/12, 01:59, PresentMon, nullgpu-1202-0159).** With `NULL_GPU` and `NULL_GPU_CS` (the card does none of the title's draws or dispatches: 8.0 ms busy) the screen is 17.05 mean, 16.79 p50, **21.79 p95**, lag-one -0.49 (long and short frames alternate). So a card of no cost still misses 60 at p95 by 5 ms: the CPU of the draw path holds it. In the diag build with the same switches (dgnull-1202-0202) the submitting thread spends 15 to 18 ms a frame in the lists' steps (refreshes 7 to 10 ms over 29 to 38 MB copied, copies and fills 4 to 5, planning steps done on the card 4 to 5), and the card stands idle behind it 21 ms of 37.
- **The floor without any of our draws (2/12, 02:09, PresentMon, nulldraws-1202-0209).** `NULL_DRAWS` with `NULL_GPU_CS` (no title draw translated, no dispatch; the card 5.2 ms busy): presents 16.67 mean at the 60 Hz clock, **screen p95 18.78**, p99 20.44, lag-one -0.56. So on this PC and save the screen's p95 is over 16.7 ms even when the layer draws nothing: the title's own CPU frame and the rest of the layer hold it, not the draw path. A p95 of 16.7 needs the title's or the emulation's CPU cut first; no change of the draw path, the card or the translator can reach it alone.
- Async compute (dgasync-1202-0206, diag): 3.7 submissions of the title's compute queue a frame, 26 % of its calls in submissions with a compute part; the compute queue waits 7 times a frame (5.5 for our copies in the card's memory recorded on the direct queue, 3 for steps), 8.3 handoffs. The most it could hide is the compute queue's share of 5.2 ms of dispatches.
- **`LOD_SCALE=0.3` in the launcher (2/12).** Video lod03vid-1202-0226: ferns absent 0 of 3,720, pot 17 in 8 times (21 in 9 at 0.5 with the night's switches), 0 bad frames of pops. A CPU profile of the release (cprof2-1202-0216, 16.9 s): the process on 13.2 logical cores on average (the title's threads 5.1, list threads 4.1, wide 0.85, submit 0.7); on the critical path the title's threads sleep and poll (`SleepEx`) 10 ms of a 22 ms frame and one waited 9.8 ms for a core in a frame read.

## Smaller pool blocks for windows, 2/12 (diagnostics, quick-diag of `claude/mem-cut`, 40 s each)

- mb0 (base, 64 MiB blocks): card memory the CPU maps 52 blocks 3,328 MB holding 1,986 MB, PC pool 19 blocks 1,216 MB holding 937 MB; holes in all 1,583 MB. 8.9 GB private, 19.4 GB committed, card 8.6 GB.
- mbk8 (`VICTORY_BAR_BLOCK_MB=8 VICTORY_COPY_BLOCK_MB=8`): 348 blocks 2,784 MB holding 2,021 MB, PC pool 103 blocks 824 MB holding 533 MB; holes in all 1,042 to 1,173 MB. 8.8 GB private, 19.0 GB committed, card 8.3 GB. No freeze in the world in either.
- Windows of which no page was ever copied: 1,055 to 1,103 windows, 370 to 384 MB; pages never copied in the others 463 to 477 MB. These are the reach of root views, which shaders may read; only sparse buffers would not commit them.
- Verdict: some 0.4 GB of commit and 0.3 GB of card memory, 0.1 GB of RAM, below the branch's own bar for RAM; merged and on in the launcher (owner's call, 2/12) for the commit and card memory it gives back.

## The frame recorder works on this PC, and the first replays (2/12)

`VICTORY_RECORD_STREAM=1` (page hashes in place of whole CPU baselines) records a frame of the street with the title running: capture-3, 73 submissions, 338 lists, 2.9 GB of card memory, 1.2 GB of CPU changes, 14.4 s standing (`VICTORY_NO_WATCHDOG=1`). The first capture (capture-2) lost the card in replay: the up queue's copies were on a queue the recorder does not keep, so the scatter pass read stale offset pairs (72,453 of 122,606 out of range). The recorder now turns the up queue off; capture-3 replays whole, with the picture's bytes those presented.

Replay of capture-2 (scatter pass left out), median of 7, ms on the card:

| Experiment | ms |
|---|---|
| none | 17.35 |
| `--skip-hash-passes` (our compares) | 15.29 |
| `--no-barriers` | 16.80 |
| `--merge-barriers` | 17.38 |
| `--awake` | 17.13 |
| `--buffers vram` | 18.29 |
| `--batch-clamps 1` | 23.05 |

capture-3 (whole, up queue's copies on the drawing queue): 20.14 ms. By kind: dispatches 4.62, indirect dispatches 3.48, indirect mesh draws 3.23, draws 2.01, our compares 1.72 (571), PC-to-card buffer copies 1.07, texture copies 0.75, our argument clamps 0.68, barriers 0.42. Costliest title programs: one compute dispatch 1.09 ms (the gather program of 30/11), one 0.45 ms, then mesh pairs of 0.3 to 0.4 ms. Our own passes are about 2.4 ms of the card; the title's work is near 17 ms.

## What holds the frame is the CPU: budget and slope, 2/12 (branch claude/free-cores)

Trace cprof2-1202-0216 (release, 16.9 s): 8 cores, 16 logical, all busy 66 % of the time; ready-delay is a third of the chain to the present (10.8 of 33 ms: title 7.3, ours 3.5), and the critical threads ran with a busy SMT sibling 82 to 95 % of the time. The title pins ten recorders to logical CPUs 8-12 and 40 s of 84 s there were ours. Full budget and the numbers behind it in `<data dir>\rea\free-cores-findings.md`.

- fcburn2-1202-1752 (quick-diag, `VICTORY_AB=2,VICTORY_BURN,VICTORY_BURN_MORE,VICTORY_RECORDERS_ROOM`, `VICTORY_BURN=4`, 20 full cycles, level 45 ms, PresentMon p50 48.3 p95 61.0): two burning threads +2.10 ms (+0.90 to +2.82), two more +1.26, four against none +3.05: 0.6 to 1.0 ms of frame per logical CPU taken.
- Same run, all unpinned threads off CPUs 8-12 (default CPU sets, probe removed): +1.12 ms (-0.51 to +1.70), 13 of 20 cycles worse. No gain from placement, as TITLE_WIDE and LIST_AWAY said; this one moved every unpinned thread.
- Not built: cheaper wide fork-join and fewer list locks (WIDE_ADAPT, LAZY_WAKE, SPIN, LT_VIEW_CACHE, VIEWS_PERSIST, TABLES_FAST are tried; no lock site over 0.75 % of list CPU). What has mass left is the title's own wake/wait traffic (about 1.3 CPU) and its main-thread poll loop (0.26 CPU).
- `VICTORY_BURN_MORE` (diagnostics, joins `VICTORY_AB`, with `VICTORY_BURN=4`): the third and fourth burning threads follow their own switch, so one run has none, two and four.

### VICTORY_FENCE_PARK: the title's fence wait parks on the value instead of spinning on Sleep(0), 2/12 (branch claude/free-cores)

What it is. The title's fence wait is one loop in its image (read the value the fence holds, compare, `Sleep(0)`, read again). The loader patches the one `call Sleep` in that loop (a 5-byte `call rel32`, place and expected bytes in the title's facts, checked against the build's hash) to a stub that calls `fence_park::park(at, wanted)`. With the switch on, `park` reads the value once; if it already reaches the target (or is all ones) it returns; else `WaitOnAddress(at, &seen, 8, 1 ms)`. The title's loop reads and compares again after every return, so a wake can never end the wait by itself (no early wake), and the compare inside `WaitOnAddress` cannot miss a write after the read (no lost wake). The wake side already existed (`fence.rs` and `queue.rs`: `WakeByAddressAll` on the value after the write). Off: `VICTORY_FENCE_PARK` unset, the image is not touched; live with `VICTORY_AB`: the stub is there and the gate decides, off means the original `Sleep(0)`.

Run fcpark3 (quick build, ab feature, PresentMon on, `VICTORY_AB=15,VICTORY_FENCE_PARK`, 300 s, 20 phases of 15 s after the first four; level of the frame about 20 ms):
- The thread that polls (the title's main-thread fence wait, one thread): CPU 0.30 CPUs off, 0.08 on (ten and nine phases, each phase 0.27-0.33 and 0.07-0.10), so 0.22 CPU freed. Sampled with per-thread processor times once a second.
- Calls of the wait per second: about 250 000 to 320 000 spins off; on, 340 a second, all of them slept on the value (35 percent ended by a wake, 60 percent by the 1 ms cap).
- Frame, paired on minus off (next phase after each off phase, nine pairs): mean +0.1 ms, median 0.0 ms, p95 +0.4 ms (on better in 4, 4 and 2 of 9). Medians of the phases: off 20.3 / on 20.2 ms; p95 25.4 / 25.5 ms. The whole-run PresentMon (p50 21.2, p95 32.4 ms) mixes both sides and the load, so it is no measure of the switch.
- Two other runs show the same: fcpark2 (same exe, log of the hook silent) mean +0.1, median 0.0, p95 +0.2; fcpark (the exe built before the hook, a null run of the same A/B) mean +0.2, median +0.4, p95 +0.5, on later in each pair, so a fixed order costs a few tenths of a millisecond.

Verdict. The switch does what it says (0.22 CPU less on the title's main thread), the picture is the same by construction (nothing of memory or order changed), and the frame does not move beyond about 0.3 ms. The slope of 0.6 to 1.0 ms per CPU predicted 0.13 to 0.22 ms, which is under what this A/B can tell. Not worth enabling for a gain; kept off. The 60 percent of waits that end by the cap say the value cell is not always the address that is woken (a write by the title's other threads, or by a path without the wake); that costs at most 1 ms of latency in a wait the title was spinning in anyway, and no frame effect was seen.


## VICTORY_PRESENT_DEADLINE: the Present held to the tick, floor run pdl-1203-0026 (3/12, branch claude/title-floor)

What it is. With the switch on, the title's flip wait (kind 2 of `frame::wait`) ends `VICTORY_PRESENT_LEAD_US` (2000) before its tick, and the DXGI Present is held to that tick: on the send thread (`send_thread::queue_present`) or inline (`host.rs`), by a high-resolution waitable timer set `VICTORY_PRESENT_SPIN_US` (800) short of the tick and a spin for the rest. The tick travels with the present (`Shown.deadline`, set at PresentX). Only the time of a call moves; no byte, no order of lists, and the title reads the same ticks. Off: the flip wait ends on its tick as before. Counters (`frame::pace_report`, in the frame-rate line of quick builds, both arms, cumulative): presents ready before the tick and after it, arrival and call lateness against the tick (p50, p95, bucket edges). Toolchain: std's sleep measured 0.51 ms over for 1, 3 and 7 ms requests (p95 0.53, 200 each, rustc 1.98.1, no timeBeginPeriod in the probe), so the tick wake of our own clock lands 0.5 ms late by itself, which is why the timer is set 800 us short.

Run (quick `ab` build of commit 878fd08b of claude/title-floor, `VICTORY_NULL_DRAWS=1 VICTORY_NULL_GPU_CS=1 VICTORY_FRAME_INTERVAL_MS=16.667 VICTORY_AB=4,VICTORY_PRESENT_DEADLINE`, PresentMon 100 s, no trace, no video; 22 phases of 4 s from phase 69, 11 per arm, 0.3 s dropped at each phase start):
- Presents (MsBetweenPresents): off n 2440 mean 16.67 p50 16.668 p90 17.06 p95 17.37 p99 19.48; on n 2420 mean 16.76 p50 16.667 p90 16.73 p95 18.84 p99 26.32. Display change: off p95 18.12 p99 21.47; on p95 20.41 p99 33.35.
- Per phase (medians of the phases' own p95): off 17.11, on 16.83. Calm phases (no interval over 25 ms): off 10 phases p90 16.98 p95 17.07; on 7 phases p90 16.67 p95 16.69 (display p95 17.78 off, 17.38 on). Four of the 11 on phases (73, 75, 87, 89) had bursts of 20 to 52 ms intervals, against two of 11 off (76, 88): the whole-run tail is those bursts. Not significant with one run; the cause of the bursts is not established.
- Counters (windows of 5 s inside the PresentMon span): off 0 % of presents ready before the tick, p50 arrival 500 to 750 us after it (the 0.5 ms wake plus the chain); on 86.5 % ready before the tick (2,725 of 3,152), the call at the tick (p50 0). In calm windows 94 to 100 % ready before the tick; in the burst windows 27 to 54 %.
- Reading: the floor in calm stretches is pacing, not volume: the frames are done before the tick (94 to 100 % of them in calm windows; how long before is not read, the arrival is bounded by the lead), and holding the call to the tick takes the p95 from 17.07 to 16.69 and the p90 from 16.98 to 16.67. The late frames (13.5 % over the whole on arm, nearly all in the burst windows) are CPU volume or a hiccup of the PC, and they set the whole-run p95 and p99, which the switch does not cure (it was worse in this run, by the bursts).



## Present deadline, bursts explained and a second floor run, 3/12 (branch claude/title-floor)

- Bursts of pdl-1203-0026 (20 to 52 ms intervals in phases 73, 75, 87, 89 on, and the first second after 75 and 87 in 76 and 88 off): the log has nothing at those moments (info for the layer: no freeze, no STANDING line, no pipeline being made, no texture or streaming line; one WARN in the run, 4 minutes earlier). `paging.csv` has a storm of hard page-ins at each: Pages Input/sec 17,464 (21:26:56, phase 73), 14,569 and 3,000 to 6,800 (21:27:03 to :07, phase 75), 14,933 and 9,792 (21:27:54 to :55, phase 87), 8,058 (21:28:01, phase 89), against a median of 726 and with 3.5 to 5.3 GB available. So the bursts are memory paging of the PC, not the pacing. The frame-time lines in them alternate long and short (20.5 / 13.3 / 18.2 / 15.5 ...): late frames re-anchored to the grid.
- Probe outside the game (`hr.rs` in the session's scratch; CreateWaitableTimerExW high resolution, 300 waits each, 12 busy threads on 16 logical, with and without timeBeginPeriod(1)): at normal priority the wake overshoots 1.1 to 5.6 ms at the median and 14 to 20 ms at p95 (max 22 to 40 ms) for 1 to 16 ms waits; at time-critical priority p50 0.04 to 0.5 ms, p95 0.38 to 0.55, p99 0.51 to 0.58, max 0.62 ms. Idle PC, normal priority: p50 0.34 to 0.51, p95 1.5 to 2.1, p99 2.7 to 3.4 ms. So the hold now runs at time-critical priority (restored at its end) and the timer is set 0.6 ms (the measured p99) short, with a spin for the rest; the first run's 0.8 ms at normal priority could wake late under load.
- Run pdl-1203-0035 (same recipe: quick ab build, NULL_DRAWS + NULL_GPU_CS, `VICTORY_AB=4,VICTORY_PRESENT_DEADLINE`, PresentMon 100 s, 22 phases of 4 s, 0.3 s dropped at each start). MsBetweenPresents: off n 2436 mean 16.68 p50 16.67 p90 17.17 p95 18.23 p99 20.87; on n 2431 mean 16.68 p50 16.67 p90 16.81 p95 17.49 p99 20.73. Display change: off p90 17.63 p95 18.40 p99 20.54; on p90 17.13 p95 18.44 p99 21.73. Medians of the phases' own p95: off 17.61, on 16.90; in the 8 calm phases of each arm (no interval over 25 ms): off 17.59, on 16.84. Phases with bursts: 69 on, 86 off, 87 on, 88 off, 89 on, 90 off (3 and 3: in both arms, as paging predicts).
- Reading: the hold takes the presents' p95 down by 0.7 to 0.8 ms (calm and whole run), and the p90 by 0.36 ms; the display-change p95 does not move (18.4 both), and the tail (p99 20.7 against 20.9) is the PC's paging, which the switch does not touch. 16.7 at p95 is reached in calm phases only.



## Present deadline waits for the card too, runs pdl-1203-0052 and pdl-1203-0058 (3/12, branch claude/title-floor)

What changed. In the hold, before the timer, the send thread signals a fence of ours on the host's queue (ordered after every list executed so far), waits on it for at most the time left to the tick less the spin, and then holds to the tick (`send_thread::card_done`, `frame::hold_present`); if the card is not done the present goes at the tick as before (it queues behind the work). The counters say, per run, how often the card was done when the hold began.

Both runs: quick ab build, `NULL_DRAWS` + `NULL_GPU_CS`, `VICTORY_AB=4,VICTORY_PRESENT_DEADLINE`, PresentMon 100 s, 22 phases of 4 s (0.3 s dropped), no trace, no video. **Both ran in "Composed: Flip", not in the Independent Flip of pdl-1203-0026 and -0035**: the display follows the compositor, MsUntilDisplayed p50 6.3 to 7 ms, and MsBetweenDisplayChange p50 is 18.7 in both arms. The cause of the mode change is not known (the window state of the PC at those runs; not looked into). So the display-change column of these two runs says nothing about the hold.
- pdl-1203-0052 (lead 2000 us): presents off n 2417 p50 16.48 p90 24.49 p95 26.34 p99 30.75; on n 2428 p50 16.67 p90 23.92 p95 25.81 p99 29.55; display change p95 25.03 in both arms. The whole run was disturbed (presents p95 26 in both arms). Card done when the hold began: 317 of 6,372; not done 6,055.
- pdl-1203-0058 (`VICTORY_PRESENT_LEAD_US=4000`): presents off n 2437 mean 16.66 p50 16.67 p90 17.00 p95 17.13 p99 18.81; on n 2427 mean 16.77 p50 16.67 p90 16.68 p95 16.79 p99 17.31. Display change off p50 18.75 p95 18.80 p99 25.01, on p50 18.74 p95 18.80 p99 25.00 (Composed). Counters, on arm: ready before the tick 96.0 % (10,559 of 10,997), arrival p50 -3,000 us and p95 -700 us, the call p50 +100 us and p95 +300 us; card done when the hold began 2, not done 10,557.
- Reading: with the lead at 4 ms the presents reach the tick almost every time (call p95 0.3 ms after it) and the presents' p95 is 16.79 ms against 17.13 off. The card is almost never done when the hold begins, even 3 ms before the tick (2 of 10,559): the card runs more than 3 ms behind the CPU path, so the flip follows the card's completion, not our call, and waiting for it cannot put the flip at the tick unless the title's work is done more than the card's lag earlier (it would take a lead near 8 ms or more). Whether the display change moves in Independent Flip was not measured with this build: the two runs were composed and no further run is made.



## The flight recorder (3/12, branch `claude/flight`; compiled, microbenched, not run in the title)

What it is: `flight.rs`, on by default in every build (`VICTORY_FLIGHT=0` off). Rings of 32-byte events a thread fed by the existing `timeline::span` sites, the card's time of each submission from two timestamp lists around it (`VICTORY_FLIGHT_CARD`), counters (`tally!`), a line a second, dumps at a freeze, a crash, F10 and exit, and `scripts/flight/summary.py`. Docs: `docs/render/10-tools-and-debugging.md` section 5.5.

Measured (microbench `flight::tests::the_record_path_costs_little`, `quick` profile, this PC): a push into a ring 1.1 ns; a span too short to keep (two clock reads and a compare) 14.1 ns; a kept span's end 14.2 ns (clock read, the thread's ring, the push), about 21 ns with its begin. Spans are at lists, jobs, submissions and the title's calls, not at draws; at 6,000 draws a frame the cost is the span count a frame times 14 to 21 ns: a thousand spans a frame is 0.014 to 0.021 ms, ten thousand 0.14 to 0.21 ms. The line a second prints the events a frame (kept ones); span opens are not counted. Not measured: the two timestamp lists a submission (about 40 submissions a frame): the A/B is `VICTORY_AB=2,VICTORY_FLIGHT_CARD`.

Not proven (needs the single confirmation run): that the card's stamps come out sane in release (the timeline's did, in diagnostics runs), the events a frame, the cost of the lists, the size of a dump.

## Phase 1, native memory: probe and replay ceiling (3/12, branch claude/phase1-mem; nothing of the mechanism built)

Probe `tests/native_mem_probe.rs` (run by hand): a GPU_UPLOAD heap maps below 2^40 inside a reserved hole on the 4070 SUPER (BAR 16 GiB). CPU writes into it run at 22 GB/s (records of 128 to 480 bytes: 5.7 to 21 ns), but a scalar read costs 0.5 to 1.6 microseconds and a sequential one 0.015 GB/s (0.92 with movntdqa). Replay switches: `--buffers gpuup`, `VICTORY_REPLAY_NATIVE=<width>:<from>:<to>` (the CPU's writes land in the card's copy at once; the layer's copies into the range are left out) and `VICTORY_REPLAY_COPY_CENSUS=<cuts>`. Capture-3, 9 loops, picture identical in every run: base 19.50 to 19.90 ms; the first 28 MB of the title heap native 19.24; the whole heap native 19.06; the layer's copies from PC memory to the card are 20.5 MB a frame (heap 12.8 MB) and cost 1.08 ms. The heap as a GPU_UPLOAD resource with UAV costs the card nothing (19.56). Ceiling for the heap: about 0.45 ms of card for its first region, 1.0 ms for all three with their compares; the pools' compares (1.2 ms) need a proof of which ranges the CPU reads.


### Native R2, stage A (3/12): the counter of CPU reads, and what is not built

`VICTORY_NATIVE_R2=1` (off by default, read once, `native_r2.rs`) today only counts: the stats line `native r2:` gives R2's range and size from the title's chunk globals (places in the title folder: `r2.area_global`, `r2.records_global`, `r2.chunk_global`) and the CPU reads of R2 by the layer per frame (calls, MB), taken where title memory is copied into host buffers (`copy_mapped`: refreshes, fills, copy steps). The census of 2/12 gives the size of what it will show: 9,860 reads and 13 MB a frame, 4.75 ms of thread time. Any such read is a stall of 0.5 to 1.6 microseconds once R2 is card memory, so the placement needs this count at zero (fills as card copies) before it can be on. The census code of claude/native-mem (origin.rs) came along; its chunk globals now read from the title folder, not the tree.

Not built, and why. (1) R2's pointers lie below 4 GiB (this run: 0x1b180000 to 0x1cc80000) at an address the layer picks in `XMemVirtualAlloc` of one block that the title cuts into five regions and maps; the driver picks the address of a CPU-mapped GPU_UPLOAD heap, and only a hole of exactly the heap's size, made at launch at the address R2 will have, makes that pick certain; the offset of R2 in the block (sizes of R0 and R1) is a title fact not in the tree yet. (2) The 182 MB title buffer must become one GPU_UPLOAD resource whose first 28 MB are the title's own pointers, and the refresh, watch, compare and fills must skip that range: changes in `shadow.rs`, `host.rs` and `xmem.rs` that the replay cannot test (it has no title memory), so the only proof would be the live run. (3) R0, R1 and the 16 GiB reservation: the title writes R0 and R1 every frame (9.5 and 11.8 write faults a frame), nothing reads them in a refresh, but nothing proves that no list reads them either; the layer's asks are lists' declared ranges, so skipping the asks is unsafe until a run counts, per ask, the bytes found changed (the counter does not exist).

### Native R2, stage B (3/12): built, compiled and gated, not run

`VICTORY_NATIVE_R2=1` now also places the heap (off by default; everything below is behind `native_r2::ACTIVE`, so without the switch no path changes).

- Mechanism proved without the game (`native_r2_hole_below_4gib` in `tests/native_mem_probe.rs`, 4070 SUPER): with the address space closed around `CreateHeap` but one hole of 0xAE00000 bytes below 4 GiB (2 rooms of 32 MiB open above), the driver maps the GPU_UPLOAD heap on the hole's start (0xf5200000); the space is closed for 5.2 s, so the heap is made at launch (`xmem::prepare_card_memory`).
- The title's block: R2 to R4 are its last `r2.heap_bytes` (title fact, 182452224) bytes, so the block's size gives R2's place: at the block's `XMemVirtualAlloc` (32-bit, kind 0x42000) the layer reserves only `[heap - (size - heap_bytes), heap)` (a margin of 64 MiB below the hole, held free since launch) and the title's block ends on the mapping. R0 and R1 are as before.
- The title's calls over the heap (`VirtualFree` splits, `XMemMapPhysicalPages`) answer as done (counted: "title calls over it answered as done"); the replace-placeholder calls already returned at once. Physical pages the title allocates for R2 to R4 stay allocated and unused.
- Buffers and windows over the heap are placed in it through the in-place path (`Shadow::placed`: no host copy, no write watch, no refresh, no compare). Fills of constants and copies whose source lies in it are copies on the card (`HostList::card_fill`, `place_copy`, `place_source`, the descriptor table of constants in `draw.rs`, `fill_scratch`, now in `host/place.rs`); `memory.rs`'s streamed-structure walk leaves it alone. CPU reads of the heap by `copy_mapped` and `read_into` are counted on the stats line.
- Every step that fails (no title fact, no card support, no hole, mapping off the hole, block of another size, reserve refused) leaves the old path and says so once: "falls back to the old path".
- Write-watch asks now count the bytes found written per origin (`origin` census line: "found written"), the proof needed before skipping asks on R0, R1 and the 16 GiB reservation.
- The offset of R2 in the block is not a static fact: R0 and R1 are scaled by a value the title asks the device for (routine at `0x145c5ff00`), and their sum is the block's size minus `r2.heap_bytes`; the layer takes it from the call.
- Not proved: all of it in the title (the replay has no title memory). The combined run must show the log line "R2 to R4 are the card's memory", `answered` at some tens, no "falls back" line, and the CPU reads of the heap per frame at or near zero. A read left there costs 0.5 to 1.6 microseconds; the heap cannot be un-mapped once the title runs, so a count above zero is read on the stats line and the switch stays off.
## Batching our compares and clamps: the replay says the dispatches are not the cost, 3/12 (claude/np-hair, capture-3, 9 loops, ms on the card)

- Already in the tree: `VICTORY_CARD_PASS_JOIN` (on by default, `host/card_join.rs`) joins the spans of one copy into a table of runs; `INDIRECT_BATCH=2` (default) joins clamps until the title waits. What remains in capture-3 is one dispatch per copy (511 of ours, 323 of one group, 11,134 pieces of 64 KiB in all: about 730 MB hashed a frame) and 187 clamps of 4 groups, each behind a title wait.
- Base 19.4 to 19.8 (runs of this session 19.43, 19.51, 19.70, 19.85). `--skip-hash-passes` (all 571 dispatches): 17.6 to 18.1 (-1.7 to -1.8). New `--skip-small-compares` (the 372 one-group dispatches only, 20 MB): 19.8 and 19.3 against bases of 19.4 and 19.9: nothing. So the work of the compares sits in the big dispatches (bandwidth), not in the dispatch count; the 3 us a dispatch of `--timing detailed` is the timestamps' own serialisation, as the dispatches have no barrier between them and overlap. A table walked by one dispatch over every copy would save at most what the small ones cost (about 0 ms) and needs a view over many resources (bindless heap or heap-wide views): not built.
- Clamps: `--skip-clamps` and `--batch-clamps` do not apply to this capture ("181 clamp passes became 101, of 0 records": the records are not in it), both give 27 to 29 ms because the arguments stay unclamped; no number for batching them. Each clamp sits between a title wait that writes the arguments and the execution that reads them, so no batch can pass the wait (what `BATCH_PAST_WAITS` -0.15 already tried).
- Verdict: reject (measured ceiling about 0 for the compares; clamps not measurable here and bound by the title's waits). The flag `--skip-small-compares` stays in the replay as the tool for that bound.


## What the compares hash, by region, and what narrowing them can win, 3/12 (claude/np-hair, capture-3)

Census (the replay's compare results dumped with `--images <folder> --texture <results buffer>`, mapped to the recorded passes; in `<data dir>/rea/claude-np-hair-compare-census.md`): 11,323 pieces of 64 KiB hashed a frame (10,958 compared, the rest hashed after sends); only 428 differ (3.9 %). 3,367 pieces (31 %) lie in 279 copies no shader changed this frame (22 of them of 4 to 24 MB, 5.6 MB ones in a row of ten: 91 pieces each); the other 7,591 lie in 105 copies of which 428 pieces differ. 2,149 pieces are the second or third pass over a copy in a later submission (the 50 MB and 25 MB copies twice, the 2 MB ones three times). The 174 MB heap holds 2,810 of them (71 differ).
- New `--compare-oracle <results.bin>` (replay): cuts each compare pass to the pieces the earlier run found changed (first to last flagged piece of a run), a perfect predictor of shader writes. 7,957 of 11,323 pieces gone: 19.51 and 19.44 to 18.5 and 18.6 on the card (-0.8 to -0.9 ms, median of 9, two runs), picture the same bytes as presented (blake3 58c417dc0a39a5dc). `--skip-hash-passes` is -1.8. So no narrowing of the bytes can win more than about 0.9 ms here, and the pool share of that is about 0.6.
- Classes. Written only by the CPU: not compared (only ranges a shader may store through are declared; `write_skip` already leaves out programs without stores); the hashes after sends are 365 pieces. Unchanged since the last hash: no generation counter exists for what a shader writes, the compare is the only detector, so skipping a piece on history is `COMPARE_RARE` (unsound, out). Written by the card and read by no CPU: the copy can be held on the card without a compare (`lazy.rs`: a held piece is never fetched, a touch lands the card's bytes whatever the compare said), but holding needs private whole pages and a copy the CPU never touched, known only live; the pieces held today are about 25 MB of the 3,100 MB (tun-sw1-1202-1608), so skipping the compare of held pieces is worth about 0.06 ms.
- The one sound narrowing that is left is per view: declare only the unordered-access views a program stores through (`readable_now` declares every view of a program that stores at all). That is the store marks (`claude/gpu-marks`, parked), with the same ceiling: about half of 0.9.
- Verdict: reject a new narrowing here (oracle ceiling 0.9 ms, a realistic one 0.4); the oracle stays as the tool.


## Store marks merged onto np-hair; the later passes over a copy, 3/12 (claude/np-hair, capture-3)

- `claude/gpu-marks` (the corrected check, `VICTORY_STORE_MARKS=1`, `_USE`, `_CHECK`) is merged (1e9f76d9; only `docs/tried.md` conflicted). Off by default: the replay of capture-3 with it unset and with `VICTORY_STORE_MARKS=1` gives the picture of the presented bytes both times, and the card at 20.8 and 19.6 ms (noise between two runs, no change expected: the replay plays the compares the capture recorded, whole, and gives the programs no marks words, so marks cannot be measured in it). Gates: build quick-diag, clippy of victory-gpu, victory-shader and victory with `-D warnings`, `cargo xtask policy` (462 files), the registry and marks tests. What marks need is one live run with `VICTORY_STORE_MARKS=1 VICTORY_STORE_MARKS_CHECK=1` first (the check counts changed pieces with no mark: it must say 0), then `_USE` against the oracle's 0.9 ms (the ceiling of what any narrowing can save here).
- A mark is per piece, finer than the per-view declaration asked for; a per-view cut alone would keep every piece of a view a program stores to anywhere in it, so it was not built apart from it.
- The 43 copies compared in more than one submission: 4,266 pieces in their first passes (118 flagged), 1,691 in later passes (88 flagged, 5.2 %). The later passes find real changes, so skipping a later pass by what is known without the marks is unsound (88 pieces a frame lost); with the marks a later pass leaves out the pieces no program of that submission stored to, which is the same cut at the piece.

### VICTORY_ASYNC_NO_ORDER: the one A/B with a queue trace (3/12, claude/async-live, asyncord-1202-2128)

`VICTORY_ASYNC_NO_ORDER` (a bound, off, `host/async_compute.rs`) drops the layer's waits between the queues: `Deps::place` of both queues except the title's value waits, the compute part's wait for the sends' list, the direct queue's waits before sends, tile mappings and the fetch, and the direct tail's wait for the compute lists. Kept: the handoff of texture states and the retire queue. The picture can be wrong; it measures what the order costs. Run: `quick` build with `ab`, `VICTORY_AB=6,VICTORY_ASYNC_COMPUTE,VICTORY_ASYNC_NO_ORDER` (all four arms in turn, 6 s phases), PresentMon 200 s, a DxgKrnl trace of 26 s (phases 28 to 31), street save, `PRELOAD=1 AT=55`, screen-size swap chain; a build of another agent ran during the measure (frame p50 23.6 ms over the run). Trace read with `<data dir>/tools/gqa`; contexts told apart by their packets (compute: render packets and waits only in the phases with AC on).

- **Trace, a frame (5 s of each phase after its first second, frames from the log, ETW on so the frame is 28 ms):** drawing run / compute run / both at once / card wall (union) / drawing waits, in ms. AC off 24.96 / 0 / 0 / 24.96 / 0.66; NO_ORDER alone (AC off) 24.65 / 0 / 0 / 24.65 / 0.50; **AC 20.55 / 5.16 / 0.03 / 25.68 / 4.46**; **AC + NO_ORDER 21.17 / 5.53 / 2.50 / 24.20 / 0.90**. With the layer's order the queues overlap 0.03 ms of 5.2; without it 2.5 ms of 5.5 (45 %), the card's wall time falls 1.5 ms against AC and 0.6 ms against AC off, and the drawing queue stops waiting for compute (4.46 to 0.90 ms). The compute queue still runs 5.2 to 5.5 ms for 2.6 ms of the title's lists on the drawing queue, so most of what the overlap hides is paid back.
- **PresentMon, phases 8 to 27 (4 to 5 phases an arm, outside the trace), means of the phases:** GPU busy AC off 20.88, AC 21.15, NO_ORDER alone 20.67, AC + NO_ORDER 20.27 ms; frame 23.83, 23.60, 23.19, 23.88; display p95 27.45, 27.29, 26.67, 29.28. All phases 8 to 35 (6 to 7 an arm): busy 21.02, 21.37, 20.81, 20.42; frame 25.07, 24.96, 24.54, 25.03; display p95 31.40, 30.76, 30.45, 32.34. The frame does not move with the card (CPU lists 80 to 85 ms a frame over the threads, GPU wait 2.5 to 4.6 ms): no gain shown, and single phases are inside the noise. No absent.py and no video: the bound may write wrong bytes.

### What the live compute queue carries beyond the title's compute lists, and the design of a (+b) (3/12, claude/async-live, read from the code and from asyncord-1202-2128; no run)

**Carried by the compute queue (code):** (1) the title's compute lists with what the layer records into them: argument clamps of indirect dispatches and barriers (the replay's `c` lists have these too, they are host lists as captured); (2) the state prelude of each compute list (`make_state_prelude`, moves between compute states; the moves out of or into a drawing state go to a direct handoff list); (3) **the compare of a submission whose last run is compute** (`host.rs` card_before, `check_compute`: `tail_compute`): our hash compare of the copies in the card's memory, a separate list behind the title's lists. Not carried: the sends (direct queue, inline), the card steps and fills (direct), the clamps' scratch work outside title lists, the present. No timestamp queries in a release build; with `TIMING=lists` (diagnostics builds) the stamps are in lists and state preludes only, not in the compare list, so that run would not name the compare either. **The replay has (1) and (2) but not (3):** the capture's compare lists have no title queue, so `--two-queues` leaves them on the drawing queue.

**What it adds up to (trace asyncord, a frame, drawing run / compute run):** AC off 24.8 / 0 (mean of the two off arms); AC 20.55 / 5.16; AC + NO_ORDER 21.17 / 5.53. The drawing queue loses 4.25 ms (AC) and 3.6 ms (AC + NO_ORDER); the title's compute lists are 2.0 to 2.6 ms of that (replay); the rest, 1.2 to 1.65 ms, is the compare moved to the compute queue (the compare is 1.5 to 1.7 ms a frame in all, `card-ours2`; 8 of the 9 submissions with a compute part carry copies). What is left on the compute queue beyond both (0.9 ms in AC, 1.9 ms in AC + NO_ORDER) is the compute state preludes and, in AC + NO_ORDER, the slowing of both queues while they run together (run time of both 26.70 ms against 25.71 with no overlap: 1.0 ms of the 2.5 ms overlapped is paid back). **So the "2.4 ms extra" of the first trace pair (gqa against gqb, frames counted from a different window) was the compare, which the replay never moves; it is not extra work, it is work moved that now sits in the way.** Inferred (arithmetic of two measured runs and the replay), not timed per list: the share of the compare that sits on the compute queue.

**Design a (+b), not built.**

a. *The direct queue waits for compute work by range, not by order.* `before_sends`, `before_tiles`, `before_fetch` and the direct side of `Deps::place` (Card, Steps, Ours) wait for `lc` only when they meet an in-flight compute submission. Meet means: (i) sends: the pieces they carry (the `taken` ranges of the card plan, by shadow and offset) intersect the declared and compared pieces (`CardRange.declared`, `span`) or the hash slots of a compute submission not yet landed; (ii) steps: the ranges a step reads or fills intersect the same set; (iii) tiles and fetch: as now (they stay ordered: a tile mapping changes what the compute queue reads; the fetch reads results). `Deps` keeps, per compute submission in flight, its `lc` value and its range set (a list of (shadow, from, to), freed when the host fence passes its number); `compute_card()` returns the largest `lc` of those that intersect, or none. Rules: 1 holds (the title writes only up to its submission; a send carries bytes it changed after that, which a list of ours in the air does not read unless the title broke the rule); 2 holds (the told-it-ran number still comes after both parts through the retire queue); 3 holds (the hashes of one piece are written by one queue at a time, because a send that carries a piece the compare is renewing waits). The case that breaks it is the ring reuse of the flicker note (a landing over memory given to the new frame): it is exactly the intersecting case, and it keeps its wait. Behind `VICTORY_ASYNC_RANGES` (off, read once, needs `VICTORY_ASYNC_COMPUTE`).

b. *One handoff per position.* The 8.3 handoff lists a frame (each a direct list, a signal of `ld` and a wait of the compute queue) merge into one per run of consecutive compute submissions that name the same textures: the first one's handoff holds the moves of all of them and the others reuse its `ld` value. Behind `VICTORY_ASYNC_HANDOFF_ONCE`. Removes up to 5 waits and signals a frame on each queue; the direct queue's handoff lists stand in its order, so what the merge moves earlier must not be read by an earlier direct list (the same texture states, checked by the existing state tracking).

c. (not now) the retire queue's order.

**Predicted card wall time of a frame (traced run, ms; not a promise).** AC off 24.8; AC 25.68; AC + NO_ORDER 24.20 (the bound, which also removed the compute queue's waits for copies, steps and the sends' list, and the direct tail wait). *a alone* keeps the compute queue's own waits (handoff chain, copies, steps): the drawing queue does not stand any more (4.46 to about 1 ms a frame) but the compute part starts where the direct queue has reached its signal, so the overlap is the one of the bound or less: 2.0 to 2.5 ms of the 5.2, wall **24.3 to 24.6** (0.2 to 0.5 ms under AC off, 1.1 to 1.4 under AC). *a + b* shorten the compute queue's waits (13.5 to 9.5 ms a frame in the bound) and the direct queue's handoff lists: a further 0.1 to 0.3 ms, wall **24.1 to 24.4**. In PresentMon terms (card busy 20.9 off, 21.15 AC, 20.27 bound) that is 20.3 to 20.6 ms: **0.3 to 0.6 ms under AC off**, against the replay's 1.5. The replay's number is out of reach live because (i) the compare, 1.2 to 1.65 ms, runs on the compute queue and 55 % of the compute time does not overlap, and (ii) the two queues slow each other (1.0 ms of 2.5 overlapped). The frame does not follow the card (CPU-bound at 23.6 to 23.9 ms); this lever does not reach 16.7 ms alone. To get nearer the replay: keep the compare on the drawing queue behind the next independent direct work, behind the wait for the compute lists of its own submission placed as late as the hash chain allows (a third step, d; it moves 1.2 to 1.65 ms back to the queue that is idle least, so its net is unknown: measure with the replay first, `--two-queues` plus the compare lists tagged `c`).

Verdict: a (implement, behind its switch, one A/B with the trace as in this run, then absent.py and the video); b (implement with a, small); c (reject until the CPU path is shown to wait for the host fence); d (measure first, in the replay).

### VICTORY_ASYNC_RANGES built; the handoff merge (b) not built (3/12, claude/async-live, compiled and unit-tested only, no run)

`VICTORY_ASYNC_RANGES=1` (off, read once, with `VICTORY_ASYNC_COMPUTE`, A/B-able; `host/async_compute.rs`): the direct queue waits for the compute queue before the sends' list (`before_sends`) and, for a submission with copies in the card's memory, in `Deps::place` (Why::Card), only when the pieces concerned meet the pieces (`Span`: copy, first and last piece) that a compute submission still in the air compares or fetches (`Deps.ranged`, set in `flight` from the card plan's ranges), by the largest `lc` of those that meet. Not changed: tile mappings, the relay's fetch, steps, textures, ours, values, the compute queue's own waits. With it off the code takes the old paths (`compute_card`, `card[o]`). Rules: 1 and 2 as in the design above (the title writes only what no unfinished list of its reads or writes; the told-it-ran number still comes behind both parts through the retire queue); 3 by pieces: a send or a compare that meets a piece the compute compare is renewing keeps its wait. Open risks, not shown by the replay (it does not run this path): the sends' list moves the whole buffer of a copy between copy and read states while a compute list may read another piece of it; compute lists read pieces they did not declare (the title's rule is what keeps those safe). Checked: clippy with -D warnings, 16 tests of the module (one new: `ranges_wait_only_where_the_pieces_meet`), policy, quick build with `ab`. The replay cannot show the picture for it (the replay's two queues have none of the layer's waits); the live A/B with the trace and the absent.py counts is the proof, in the combined run.

(b) is not built. A handoff is one direct list and one signal of `ld` for a whole submission (`HostList::prelude`, `flight`'s first segment), not one for each list; a wait is only added once per submission. So fewer handoffs a frame means fewer submissions with a compute part, that is more joining of consecutive submissions of the compute title queue (`take_along`, `VICTORY_JOIN_PARTS`, now 1 by default, `VICTORY_JOIN_MORE` in A/B builds), and not merging lists of one submission. Moving a later submission's moves into an earlier handoff needs a look at the textures the direct submissions between them name, which the line does not hold when the first is prepared. Its measured gain was predicted at 0.1 to 0.3 ms; the joining switches exist and are the way to try it.
## Native passes: the hot list, the swap mechanism and one port (2/12, branch claude/native-passes)

Replay of capture-3 (quick-diag, `--buffers vram`, median of 7; the card was over its budget, 10.8 of 10.9 GB, so the 21.72 ms is not the card's clean number; a later run of the same frame with a swapped shader read 18.54 ms, which says the noise of this PC, not a gain). By kind: dispatches 5.10 ms (1,370), indirect dispatches 4.08 (1,087), indirect mesh draws 3.87 (2,703), draws 2.40 (832), our compares 1.70, our argument clamps 0.70. Costliest title programs: gather compute 776d835da5ffa646 1.15 ms (one call), compute c4183d3cbee28e8e 0.45 (one indirect call), three mesh pairs 0.40 / 0.39 / 0.36, compute e71c92f2a86c8760 0.23 (one indirect call), a full-screen pair (vertex e340da93335e2a72) 0.19. Past the first five the list is flat (0.09 to 0.14 ms each over 40 rows). Whole list in `<data dir>\native-passes\hotlist.txt`.

- c4183d3c and e71c92f2 are bindless uber programs: 64 threads, 6,178 IR lines for the first, 96 raw buffer loads, 28 lane reads, 14 sampled reads, 6 texture stores, 30+ views bound by one call (heap buffers of 10 MB to 174 MB). A hand port needs the title's data layout first; not started. Skipping them in the replay (`--skip-shader`) wrecks later indirect arguments (34.9 ms): a skip is not a measure of a producer's cost.
- Mechanism: `VICTORY_NATIVE_PASSES=1` (off by default, read once; `pipeline/native.rs`): `Shader::dxil` returns `<folder>/<hash>.dxil` in place of the translation, where `<hash>` is the title's container hash the logs and the replay name a shader by; `1` is `<VICTORY_DATA_DIR>/native-passes`, any other value but `0` is the folder. The root signature still comes from the translation. The pipeline library keys by code bytes, so no stale pipeline loads. Stats line (info): `native passes: swapped` (hash, bytes, count). Not live-A/B-able: pipelines are made once, so compare two runs. The replay takes the same files with `--shaders <folder>`.
- Port: the full-screen vertex program e340da93335e2a72 (21 lines of HLSL, `vs_6_6`, root constants b0 and the descriptor heap), dxc-compiled. Replay with `--shaders`: 1 of 1307 pipelines made with it, 0 refused. Equality: `--images` of every texture the frame writes, md5 per file, base against swapped: 36 files differ, against 37 between two base runs (the run-to-run noise of place-giving atomics), none outside that set. A deliberately wrong version (position moved 0.3) changes 4 more textures, so the check sees this draw. The presented picture alone (blake3 58c417dc, same) did NOT see it. The port saves nothing measurable (a 3.6 KB vertex program); it proves the road.

### c4183d3cbee28e8e and e71c92f2a86c8760: why a port does not pay (2/12, claude/native-passes, replay of capture-3 only)

- c4183d3c: one indirect dispatch of 58 groups of 64 threads (arguments read from the recorded buffer, 0x3a x 1 x 1), 6,178 lines of IR, 25 views read, six textures written per thread, 286 branches. On a 56-SM card that is about one group of two waves per SM: a serial chain per thread, not throughput. Time is the latency of that chain, so a faithful hand port (same loops, same loads) keeps it; only re-tiling the work across more threads shortens it, and that needs the algorithm, not a translation.
- Ceiling by `--compare --skip-shader c4183d3cbee28e8e` (9 loops, card over its memory budget in both arms): 20.33 to 19.39 ms, -0.93 ms. This includes later work that shrinks with empty outputs, so the program's own share is nearer the 0.45 ms the detailed timing gives.
- e71c92f2: 274 groups of 8x4 (one wave each), 138 KB of DXIL, 0.23 ms in the detailed timing. Not ported.
- The translator's own overhead is only the legacy-multiply selects and integer loop state, measured flat before (`RDNA_FLOAT`, `SHADER_HOT=32`, findings 2/12 on the gather), so a port that only removes them is not expected to gain.
- Verdict: measure first. To pay, the port must split one tile over more lanes (a change of algorithm with a reduction), which needs the program's purpose read from the title's code (fast-decomp on the program's caller) before any HLSL.

- c4183d3c, read from the translation's IR (2/12, second pass; nothing built): the first 2,000 lines decode per-pixel records (packed 8-bit and 24-bit fields, 12- and 48-byte structs from three heap buffers, a texture load by the decoded coordinates), guarded by a wave ballot and a thread-id remap (64 lanes into 2x2 quads of 8x8 tiles); lines 2,000 to 2,500 hold a one-or-two-trip loop on a buffer word (cap 4,096) and a tiled-address calculation (shifts by 3 and 7, masks 60 and 0x1fffffc, a row pitch); lines 2,500 to 4,400 hold the main loop and the six texture stores (all at the same coordinates); 4,400 to 5,400 an early-out branch (a record of all ones skips the thread) and more address work. 245 of its 280 selects are the legacy-multiply guard and the per-lane predicate, not the algorithm. It uses 28 lane reads and a ballot across both waves, so its 64 lanes cooperate: splitting a tile over more lanes means a new lane mapping and a reduction written from the algorithm's meaning, which this pass of reading did not recover. No native version was written; an unproven one would not pass `--images` equality and was not shipped.

### c4183d3c spins to the loop cap: -0.4 to -0.6 ms of the frame in the replay (3/12, claude/native-passes)

- Cause found by a cap sweep on the translation (text edit of the loop's `icmp ult i32 n, 4096`, signed with the DXC optimiser tool, run with `--timing detailed`): program 0.46 ms at 4096, 0.24 at 2048, 0.13 at 1024, 0.08 at 512, under 0.05 at 128 and below. Linear in the cap: a spin. The loop is the console's "for each set bit of the tile's entry mask" (words of 32 bits, up to four, a per-entry decal-like blend of sampled layers); its only exits are the block that writes the six textures and returns, and the translator's hang guard (`count_iteration`, 4096 for compute). A wave32 half whose lanes are all dead never reaches the writing block, so it runs the 4096 passes doing nothing (the console runs the pair as one wave64 that ends when any lane has written; the split into two wave32 halves has no such meeting).
- Fix by native file: the loop's back edge also tests `waveAnyTrue` of the loop's own lane flag (`%2569 and %4004` at the latch), so a half with no live lane leaves. A dead lane never stores and the flag only goes from true to false, so what is left out does nothing; the code after the loop is the return. File `c4183d3cbee28e8e.dxil` in `<data dir>\native-passes\stack`, with `VICTORY_NATIVE_PASSES=<that folder>` or `victory replay --shaders`.
- Replay of capture-3 (card 10.8 of 10.9 GB, over its budget in both arms, so absolute ms are not the card's clean ones): program under 0.05 ms; paired `--compare --shaders-b`: -0.37 ms (15 loops), -0.61 ms (21 loops). `--images`: files differing from a base run: 35 and 36 for two runs of the native file, against a noise set of 38 files that differ between four base runs; none outside it.
- Not proven beyond this frame: that no wave ever needs a lane flag that came back (the flag only falls in the loop, read from the IR). The translator fix is general (a loop whose lane mask is empty for the wave should leave); the other loops with the 4096 cap (the gather has six, the 0.23 ms compute seven) were tried with the cap at 128 as a probe only: -0.2 ms and -0.15 ms of frame, inside the noise, no verdict.
- Method note: the signed round trip of the unchanged text (the control) changes three of the stochastic textures too; compare against the union of several base runs, not one pair.
### VICTORY_LOOP_LANE_EXIT: the loop guard's spin left in the translator (3/12, claude/native-passes, replay only)

- What it does. For a loop the translator guards with `count_iteration` whose back edge is an unconditional jump, a compute program, the back edge also tests `waveAnyTrue` of the lane's EXEC bit as it flows along the back edge (the header's EXEC phi); with no lane live the wave takes the guard's own exit (`abort_block`, a return). Off by default; read once; in the shader cache key. `VICTORY_WAVE_WHY=1` prints one line per loop looked at (`LOOP-LANE-EXIT yes/no` and why).
- Exactness (mode 1), read from the code, not run on cards beyond this frame. The flag at the back edge is the header's EXEC phi; inside the loop it can only go from set to clear. A lane without it runs no vector instruction of the loop (their guards are that bit), and every way out of the loop, taken by a lane as a per-lane branch, has the condition (with what reaching its block says) imply the header's bit (`Structured::edge_implies`, on a copy of the diagrams), so the lane cannot leave later either. So each pass left out only moves state the nobody reads, and where the spin ended (the cap, the guard's return) is where the wave now goes at once. Refused (mode 1 and 2): a pixel, mesh or vertex program (the guard discards there), a wave-wide way out (`wide`, `wave_scc`), a jump out of the loop, an indirect exit, a group barrier emitted in the loop (the lowering counts them: `Shader::barriers`; an exchange of host waves or a meeting inside the loop counts), a loop block lowered after its latch. Mode 2 skips the implication test only.
- Dead lanes that feed wave operations later: none after the return, and inside the loop no host wave is left to ask them (a barrier would be, and refuses). A console wave64 run as two local host waves (the translation of c4183d3c, `APPROXIMATE`) differs from the console already: there the all-dead half spins and returns at the cap; this makes it return at once.
- `--retranslate` of capture-3 (1,293 of 1,560 containers translate; 265 are not in the title's files): mode 1 changes 1 program (c4183d3c), mode 2 changes 14 (136986812880cead, 17af15c4015cb4b6, 2809db6c31de483d, 2cfa4a6ad9ef005a, 7168dd781ca7efb9, 73ac67482f6b6a5d, 77095215a4b360e5, 9d1d228b02e56a96, b7953a05b189dfc1, c4183d3c, c9da71da40af2e28, cd5aaf9ca7c2d8ee, d3e5b737ea7cc150, f8f50ab85e7b10bb). Most refusals: no lane bit along the back edge (2,483 loop looks, several per program), no EXEC phi at the header (686), a pixel/mesh/vertex program (219).
- Replay (card not at its memory budget now: 17.5 ms frame), paired `--compare --shaders-b`, median of 21: mode 1 (c4183d3c alone) -0.46 ms; mode 2 (14 programs) -0.48 ms. Detailed timing, 15 loops, base against mode 2, top 30: only c4183d3c moves, 0.45 to under 0.05 ms; frame 18.49 to 18.08; the other 29 rows move 0.00 to 0.01 each (compare 1.74/1.72, gather 1.11/1.10, argument clamp 0.66/0.66, the three mesh pairs 0.34/0.33, 0.30/0.29, 0.20/0.19). The 13 other programs of mode 2 are not in the top 30.
- `--images` (511 files): five base runs give 43 files that differ from the first (the noise set); two runs each of mode 1 and mode 2 differ in 41, 33, 32 and 39 files, none outside the noise set.
- Not proven: other frames, loops in programs this capture does not have (a wave that needs its EXEC bit to come back after clearing, a console wave64 with halves that exchange: the barrier test is the guard there). Mode 2 is for looking, not for a launcher.







## claude/stack: the merge of the live branches, replay check (3/12)

Merged into claude/stack from origin/main: native-mem, phase1-mem (census code unified: native-mem's origin.rs with the chunk globals read through `native_r2::area`, the watch's `found` count kept), np-hair (`late_line` moved to `host/late_line.rs` there, the `native_r2::log` call went with it), async-live, native-passes (with `VICTORY_LOOP_LANE_EXIT`), panel-ux. Registered the nine error ids the branches added (`errid.rs`); a menu line without an apostrophe (the font has no picture for it).

Review fixes, each a commit: a program swapped by `VICTORY_NATIVE_PASSES` is unmarked for the store marks (its declared ranges are compared whole); `VICTORY_NATIVE_R2` answers only calls wholly inside the heap (split, join, map, commit), zeroes the heap on decommit and release, and makes the real call for the parts outside on overlaps; the rooms of address space left open while the heap is made are 128 MiB each (the launching thread is the only thread of ours then); the card's scratch chunks take the compute list's read states on a compute list; the ring's judge and noting skip the card's heap.

Replay of capture-3 (quick-diag build, no game; runs: three base, two with STORE_MARKS+CHECK and NATIVE_PASSES=stack, two with STORE_MARKS+CHECK and LOOP_LANE_EXIT=1): the picture is blake3 58c417dc0a39a5dc in every run; `--images` (511 files) differ from a base run only inside the set that differs among base runs (34 files), save four 960x540 files that carry other ids from run to run. Card ms (median of 9): bases 19.64, 19.66, 19.63, 20.00; NATIVE_PASSES 20.45, 19.65; LOOP_LANE_EXIT 19.61, 20.07: no change measured (the replay plays the recorded compares). Not run: the game.
- **Picture quality levers (claude/quality-free, 3/12, replay of capture-3, quick-diag exe, no game).** Census of the 800-odd samplers the frame makes (heap samplers; the 1,307 pipelines hold one static sampler between them): the title sets no mip bias for its upscaled path (bias 0 everywhere, three samplers -0.5); 101 wrap trilinear (0x15) plus 8 other wrap ones, 45 anisotropic (mostly 4 and 8x, a few 16x), 116 clamp trilinear (post and tables), 57+11 comparison (shadows), 413 point. `VICTORY_UPSCALE_MIP_BIAS=-1` touched 139 samplers (material class), `VICTORY_FORCE_ANISO=16` the same set. Card, median of 9 to 15 loops, back to back: base 19.51 / 19.37, bias 20.41 (first run) / 19.38, aniso 16 19.48 / 19.46, both 19.40; a second series with `--awake`: base 20.86 / 21.14 / 21.15, bias 20.34 / 21.44, bias + aniso 20.54: identical runs spread 0.3 ms, so no cost shows above noise (card submissions busy 18.8 to 20.2 in all). Pictures: `--images` of 511 textures, base against base again 32 files differ (atomics); G-buffer targets at 960x540 differ clearly with the bias (more normal and albedo detail, mean difference 0.2 to 1.5 of 255 in most, 24 in packed ones) and less with aniso 16; the 1080p composites and the replay's final picture do not change (the replay's final picture is not a test: running only lists 0..30 gives the same hash). The replay does not run DLSS, so the gain on the upscaled picture and the preset's cost are not measured here. Judged live only.


## claude/stack combined run died at boot: the last split of the graphics block (3/12)

Run stack2-1203-1202-2321 (release exe, STACK-RUN set): int3 at image+0x19f4f58 about 20 s in, right after the NATIVE_RING hooks line. Cause: `VICTORY_NATIVE_R2`, not the ring. The int3 is the title's `if (!init_device()) trap` after `sub_142478440` returned 0; that function calls `sub_145c5ff00`, which calls the block builder `sub_141e86440`: it reserves one placeholder block, then splits it with `VirtualFree(.., MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER)` over R0, R1, R2, R3 (R4 is the rest) and returns 0 at the first split that fails. With the heap placed, the layer reserves only R0 and R1 (the heap is mapped card memory from R2 on), so the title's split over R1 names the whole of what is left of the placeholder. Probe (PowerShell, `VirtualAlloc2` of a 128 MB placeholder): the split of the front half succeeds, the split over the whole remainder fails with ERROR_INVALID_ADDRESS (487). The failing call logs nothing (no WARN: only a refused `XMemVirtualAlloc` does), which is why the log had one WARN, and the dump holds only stacks (rax 0). Fix: `native_r2::ends_at_heap`: a split that ends where the heap begins is answered as done (`title_virtual_free`). Not run in the game.


## claude/stack run stack3 (14.7 fps): what the log can and cannot say (3/12)

Read from <data dir>/profile/stack3-1203-1202-2329 and the base runs beside it, no game run.
- The release build did not write the stats lines at all: the frame-rate line of a release build comes from `frames.rs` (`VICTORY_FRAME_TIMES`-style, "(release)"); the lines of `host::Meter` (`native r2:`, store marks, async compute, `indirect mesh dispatches:`, which has no condition) were absent from the log, so their absence says nothing about the switches. Now `frames.rs` writes them (`host::switch_lines`) and, once, `switches in this process: VICTORY_NATIVE_R2=.. ...` (the value each switch has in the process).
- The cross-bus hypothesis does not hold as stated: rxpci 4.0 GB/s and txpci 1.4 GB/s are what the base runs show too (pdl-1203-0058: 3.3 and 0.84, pdl-1203-0052: 4.4 and 1.06 at 60 fps; those uploads are the layer's, rule 3). What differs is the card's work: sm 76 % at 14 fps against 30 % at 60 fps (NULL_DRAWS bases) and the card busy 65 ms. Memory pressure is not new either: the base run paged at 12,400 pages/s with 4.3 GB free, stack3 at 2,400 with 3.8 GB.
- `VICTORY_NATIVE_R2` placed in system memory is excluded by code: the heap is `D3D12_HEAP_TYPE_GPU_UPLOAD` (card memory, CPU mapped; made only if `GPUUploadHeapSupported`), and the log has no `native_r2` line at all: neither `the card's heap made at launch` nor `the title's R2 to R4 are the card's memory` nor `falls back`. Either the switch was off in that process or the launch lines went out before the log was open. The same holds for async compute (no `the title's compute lists run on a host compute queue`) and for the sampler switches (no `samplers: material samplers get a mip bias`): one-time info lines that every run with the switch on writes after the log is open.
- So the cause of the 14.7 fps is not shown by this log. The candidates by what was measured live before: async compute (dcp1: 48.8 fps and asyncord: 41.7 fps against 60, both with sm 81 to 93 % and rxpci 6.6 to 8.2 GB/s: the same signature), the ring (frame gain 0 measured), store marks (-0.57 ms measured), loop exit and R2 (never run live).
- Next run: the fixed exe, the full set, `VICTORY_LOG=warn,victory_gpu=info,victory_hle=info,victory_loader=info`, 60 s: read the `switches in this process` line first (it settles what the launcher passed), then `native r2:`, `async compute per frame`, `store marks per frame`. If it is slow again, drop `VICTORY_ASYNC_COMPUTE` and `VICTORY_ASYNC_RANGES` first.


## claude/stack run stack4 (13.6 fps, async off): the missing lines and the suspect (3/12, code only, no game run)

- **Why no `native r2`, marks or sampler lines.** The log of stack4 holds lines of the target `victory_gpu::frames` only (84), plus WARNs. `scripts/capture/capture.sh` sets `VICTORY_LOG=${CAPTURE_LOG:-warn,victory_gpu::frames=info}` for a release run and that wins over a `VICTORY_LOG=...` given as an argument. The code reaches the lines; the filter drops them (`native_r2`, `marks`, `async_compute`, `sampler` are other targets, and so are the launch lines of R2). Now the three stats lines of the switches use the target `victory_gpu::frames` (they show with the default filter). The one-time launch and sampler lines still need `CAPTURE_LOG=warn,victory_gpu=info,victory_hle=info,victory_loader=info`.
- **The card is really 3.5 times slower, not the bus.** PresentMon of stack4: MsGPUBusy 74.1 ms, frame 76.2 ms; dcp1 (live, real draws, same save): 19.3 and 20.4. The draws a frame are the same (3,500 against 3,900 to 4,200), the dropped ones too (about 160). rxpci 5.5 GB/s against 7.8 in the README, committed memory 43.1 GB against 40.8: neither is the cause. The base runs of 3/12 with 60 fps (pdl-*) had 0 draws a frame (null draws): they are not a base for this.
- **What the replay clears (same frame, card ms median of 9 to 15, capture-3).** LOOP_LANE_EXIT (one program of the capture changes, -0.46 ms), MIP_BIAS (-1 is what auto gives for the preset the launcher uses) and FORCE_ANISO=16 (139 samplers; 19.4 to 19.5 against base 19.4 to 19.5), STORE_MARKS+CHECK (the programs carry their extra stores, only the words are absent). None of them can add 50 ms to a frame of 20. The ring is a watch (no shader work; measured frame gain 0 live). PRESENT_DEADLINE and FENCE_PARK were on in dcp1.
- **Suspect: VICTORY_NATIVE_R2, the card fill (`HostList::card_fill`, host/place.rs).** Every constant buffer view the draw tables read out of R2 is, with the heap on the card, a fill done in the list: `ResourceBarrier(read -> COPY_DEST)` (every fill but the first of a chunk, since the chunk is in a read state from the one before), `CopyBufferRegion`, `ResourceBarrier(COPY_DEST -> read)`, all on the same 1 MiB scratch chunk the earlier draws of the list still read. The barrier must wait for those draws, so each fill is a drain of the card between two draws. A frame of this scene makes some 23,000 constant buffer copies (renderer port 5 notes; 5,800 card steps in front of the submission in an earlier census); `filled` of the list keeps repeats, so the count is below that, but a drain of a few microseconds times thousands is tens of milliseconds: the 54 ms found. The replay cannot show it (no title memory, so no card fill), and R2 stage B was never run in the game before stack3. Not proved: the count of fills a frame (the `native r2:` line has it: "fills or copies done on the card"), and that the barriers are the whole cost. The old path took the same bytes on the CPU or in card steps batched in front of the submission (some 3 ms a frame).
- **Next run.** One run with every switch of stack4 but `VICTORY_NATIVE_R2` unset (the ring, marks, loop exit, bias and aniso stay). If the card is back to about 20 ms, R2's card fill is the cause and needs a fix before it is tried again: fills gathered at the list's close into one prelude of copies with one barrier, or the raw in-place read of port 5 (`VICTORY_PORT_CBV=1`) for the constants that lie on 16 bytes, so that nothing is copied. If it stays slow, drop `VICTORY_STORE_MARKS`+`_CHECK` next (a mark store of each lane to one dword of a 1 MiB buffer is not measured in the replay). Use `CAPTURE_LOG=warn,victory_gpu=info,victory_hle=info,victory_loader=info` and read `native r2:` first if R2 stays on in a second run.


## claude/stack run stack5 and the fix of R2's card fills (3/12, code only, no game run)

Run stack5-1203-1202-2349 (stack4's set, NATIVE_R2 unset): 49.8 fps, MsGPUBusy p50 19.11 ms against 74 with R2, STORE_MARKS_CHECK 0.00 over the run. So the cost was R2's card fill, as the code reading said. Main now has VICTORY_STORE_MARKS=1 and VICTORY_LOOP_LANE_EXIT=1 in Play-VIctory.cmd (deb8b479); R2, ring, async, bias and aniso stay off.

The fix (`host/place.rs`, `host.rs`). Before: `card_fill` recorded, in the list that reads, [barrier chunk read -> copy destination], copy, [barrier copy destination -> read] for every constant buffer; the first barrier of each fill waits for every earlier draw of the list that reads the chunk. Now the list gets a list of copies of its own (a pooled prelude list of its engine's type, opened at its first fill): the fills only record `CopyBufferRegion` into it. At the list's close (`card_fill_common`) that list gets ONE barrier call moving every written chunk from copy destination to its read states, and closes; the submission runs it in front of the list (`HostList::card_copies`, after the state prelude). The list that reads finds each chunk in its read states from its first command and moves it to common at its end, as before.

Proof by the code that no transition of a chunk still read by earlier draws is left: (1) the only `ResourceBarrier` calls of a chunk are in `card_fill_common`: one in the copies' list (copy destination to read, before any reader runs, since the queue runs that list first) and one at the end of the reading list (read to common, after its last reader); (2) `card_fill` records nothing but a copy into the copies' list, a chunk is written there from common (promoted to copy destination by its first copy; a chunk comes from the spare pool in common and goes back only when it ended the list in common); (3) `shut` is set at the close, so a fill after it is refused and falls back to the CPU read, and the copies' list cannot get a copy after its barrier. The bytes are read from the heap when the copies' list runs (just before the list, after the title submitted it), as late as before and not earlier than the title's last write.
Not proved: the card cost (no game run), and that D3D12's debug layer accepts the promotion of a spare chunk (used as read in the previous list, common after the end barrier) in a new list: the chunk is common at the end of each list that used it, which is what the promotion needs.

The `native r2:` line now says per frame: fills or copies done on the card, MB, lists of fills and chunk moves (one barrier call per list, none inside the reading lists). With R2 on again, read it first: the fills per frame (the earlier census gave some 5,800 card steps and 23,000 constant buffers), and the card at about 19 ms again.
## Public issue 3: a hang of 30 s in the first story intro, five times (3/12, branch claude/issue-3, no game run)

A player (RTX 4060 Ti 8 GB, Series S profile, 1080p, DLSS Performance) crashes five times at the same place: the title's own watchdog
ends the run (a store to address 0 in its watchdog handler) after its main thread made no progress for 30 s. The title's crash text
names the first story intro in its stream-ahead state and one unsignalled cross-queue barrier, the same one every time. The runs lasted
1 to 25 minutes. No game log came with the report, only the crash logs.

- **What the barrier is (read in the decompiler, nothing run).** The title keeps 128 barrier slots (a pool of eight-byte values in its own
  memory) and a list of the slots used in each frame. Its crash text prints the first slot of the current frame whose value is not the
  fence value the queues have reached. So the title waited, on one of its queues, for a value another queue was to give. The run
  stopped at that wait.
- **Where our line can hold such a wait for good.** The line (`queue/behind.rs`) keeps a wait, on a fence or on a memory value, until
  it is met, and passes it regardless only at a present (`Lane::step`). A title thread that waits on the CPU for a fence whose signal
  stands behind such a wait never reaches its present. Nothing in the line then moves, and the watchdog ends the run. Whether this
  is the player's case is a hypothesis: the player's game log (which lines say what the line stood at) was not sent.
- **Reproduced without the game.** The line's test with a made-up queue: a wait nothing meets, a signal behind it, no present. The signal
  is never given. With the new switch it is given after the time asked
  (`a_wait_nothing_meets_is_let_go_only_when_asked_if_no_present_forces_it`).
- **Built.** `VICTORY_STUCK_WAIT_MS=N` (off): the line stood at waits nothing meets, with no present in it, for N ms: the oldest goes
  regardless. Without it the layer behaves as before, but it says after 4 s, once per stand, up to 16 times a run
  (`E-GPU-QUEUE-BEHIND-LINE-STUCK`): the queues' first entries, with the memory value now held or the fence's value. That line is the
  first failing operation the player was asked for.
- **Not verified.** No run in the title; the picture after a let-go wait is unknown (the wait was not met, so what follows may read
  early). It beats the crash at 30 s, not necessarily a wrong frame.
- **Build unknown.** The launcher line "build unknown" was printed for every player: the tree names no builds (`KNOWN_BUILDS` is empty),
  the check never looked at the title folder. It now says whether the hash is the one the title folder describes. (The crash offset the
  player quotes is the title folder's watchdog place, so their build was the described one.)
- **clean-memory.ps1.** It read the memory figures with `Get-Counter` and English counter paths, which a Portuguese Windows does not have:
  `NullArray`. It reads the CIM class `Win32_PerfFormattedData_PerfOS_Memory` now (the property names do not change with the language).

## Card overhead audit, UAV barriers ceiling, and native R2 / PORT_CBV fixes (3/12, branch gemini/perf-levers)

- **Layer card overhead (`--skip-title-work --timing detailed --awake`, replay of capture-3, median of 7):** leaving out all 6,292 title draws and dispatches (keeping the 3 `victory:` pipelines, copies, clears and barriers) leaves **6.02 ms** `submissions busy` (20.17 ms base, 8,788 MB of 10,402 MB card memory). By kind: our compares 1.67 ms (571), PC-to-card buffer copies 1.09 ms (220), barriers 0.77 ms (2,570), card-to-card texture alias/twin copies 0.75 ms (218), argument clamps 0.68 ms (192), texture/buffer readbacks and copies 0.65 ms, clears 0.08 ms (63), changed-words dispatches 0.03 ms (52). This accounts for the ~4 ms left unnamed in `gnull1`.
- **UAV barriers ceiling (`--compare --no-barriers --awake`, capture-3, median of 7):** the frame holds 998 global UAV barriers, 36 per-resource UAV barriers, 2,596 transitions and 52 enhanced barrier calls. Leaving out all 1,034 legacy UAV barriers takes the frame from 20.17 ms (`submissions busy` 18.97 ms) to **19.01 ms** (`submissions busy` 17.94 ms): **-1.16 ms** ceiling, picture unchanged (blake3 `58c417dc0a39a5dc`). Verdict: reject runtime per-resource UAV barrier scoping (ceiling 1.16 ms even at 100 % removal, unsafe for bindless UAV writes).
- **Re-run on the merged tree (4/12, quick-diag, capture-3, 7 loops, card lock held):** `--skip-title-work`: submissions busy 6.36 ms (ours 1.66 compares, 1.08 PC-to-card copies, 0.77 barriers, 0.76 texture card-to-card copies, 0.71 clamps), picture 58c417dc. `--compare --no-barriers`: 18.46 ms on the card against the base of that day, 1034 legacy UAV barriers out, -0.91 ms, picture 58c417dc. Both agree with the numbers above within the noise of the loops.
- **Not integrated (4/12 review):** the branch's `card_fill` prelude batching (`VICTORY_NATIVE_R2_PRELUDE`) and `VICTORY_PORT_CBV_NO_SNAPSHOT` were dropped at the merge. Main holds the same two ideas, built better: the fills go into a list of their own run in front of the list (`HostList::card_copies`, one barrier call a list, none inside the readers), and `VICTORY_TABLES_INPLACE` keeps tables with constant buffers in the title's own slots (`State::constants_inplace`). The one piece kept is the `victory_gpu::frames` target of the `renderer port 5` line, so a release capture prints it.

## Store marks widened (claude/marks-wide, 3/12): why pieces are compared whole

Live line before (stack5, CHECK on, 0 misses): 2,639 pieces by their mark, 155 found changed, 8,435 whole, 14.6 draws of marked programs left whole. About 76 % of the compared pieces take the whole compare.

What a piece is whole for (code, `marks::split`, `marks_plan::declared`): a range that a draw which is not a covered one declared (an unmarked program, a view not found, title memory by address, a copy or fill outside any draw, `crate::picked`), a copy the marks' space has no room for, a piece two declared ranges lie in, and a draw of a marked program that declares a copy it binds a view of but stores through none (`covers`). Submissions with a compute list, a tail, torn, async compute or two queues do not mark at all.

Census offline (no game): `VICTORY_STORE_MARKS=1 victory translate` over the 26,180 programs of the title, with the reason of each program that is left unmarked (new lines "store marks  unmarked programs ..."). Programs with a store that cannot be marked: 525 compute, 1,438 vertex, pixel and mesh. By class (a program may have several): typed (format) buffer store 1,711; indirect jump 800; spilled user data 52; view picked by a computed index or joined 5. By set: 1,707 typed only, 796 indirect jump only, 52 spilled, 5 computed index, 4 typed plus jump. So 87 % of the unmarked programs are unmarked for one reason: `buffer_store_format_*`.

Census on capture-3 (replay `--listing`, 7,094 dispatches and draws; 6,657 of them in pipelines found in the translate list): 1,109 (15.6 %) run an unmarked program with stores; 1,075 of those for the typed store, 29 for a computed index, 5 for an indirect jump. With `VICTORY_STORE_MARKS_TYPED=1` 732 of the 1,109 become marked; 377 stay unmarked: 302 typed stores through a root view (a descriptor built from an address), 41 through a view loaded from a place that is not a fixed table entry, 29 computed index, 5 jump. The replay cannot say how many pieces these commands make whole (it has no declared ranges); the live census below does.

Built, all behind switches, off by default:
- `VICTORY_STORE_MARKS_TYPED=1` (translator, part of the shader cache key): a typed store (`buffer_store_format_*`) through a table entry at a fixed place is marked: the host gives the element size of the view (`USER_MARK_ELEMENT`, 0x10a, from `descriptor::host::view_element_bytes`), the program marks the pieces of byte `index * element` and its last byte. A draw whose typed view has no element size is not a covered one. Offline: 14,262 vertex and pixel, 2,763 compute and 8,765 mesh programs still emit; validator errors are the ones that were there (signature packing, group memory), none new. Marked programs: compute 1,070 to 1,581, vertex, pixel and mesh 1,176 to 1,827; with a store that cannot be marked: 525 to 14 and 1,438 to 787.
- `VICTORY_STORE_MARKS_NARROW=1` (live with `VICTORY_AB`): a covered draw's declared range of a copy it binds and stores through no view of is compared by the marks, not whole. A program is marked only if every store has a mark through a view `Bound` names, so a copy outside `Bound` is never written by it; with the check the compare still reads every piece and counts a change no mark said (the same test as for any marked range).
- `VICTORY_STORE_MARKS_CENSUS=1`: a second frame line, "store marks census, pieces a frame compared whole, by why", with the biggest (why, program, copy). Reasons: the class of the unmarked program, title memory by address, not a draw, a view the marked program stores through was not found, a view a marked draw declares and does not store through, a pass of ours (picked), shared piece, no place in the marks' space, the submission does not read marks. Counts only.

Replay of capture-3 (diagnostics, quick-diag, 7 loops, card lock held): base 19.78 ms median, with `STORE_MARKS=1 TYPED=1 NARROW=1 CHECK=1 CENSUS=1` 20.00; picture blake3 58c417dc0a39a5dc in both (the recorded one). The replay plays the compares the capture recorded and the capture's own (unmarked) shaders, so it cannot show the gain; the run says the switches break nothing there. Not run: the game. `translate --pipelines` (driver pipeline creation of the marked typed programs) was started and stopped after 8 minutes: not verified.

## Argument clamps without a barrier of ours: the title's own barriers publish the arguments (3/12, claude/clamps-gone, built, not run live)

- **Why the clamps go.** The census of 69 s of the street (`VICTORY_CLAMP_CENSUS`, claude/card-ours2) counted 3,500 records a frame and every bound cut nothing: no draw of 2^23 vertices, no instances cut, no dispatch cut, no all-ones record, no refusal by the budget. The clamp guards a record that is not the title's (a dropped program leaves what the memory held); `VICTORY_CLAMP_SKIP` keeps it while a pipeline is being made and 20 s after. Replay of capture-3 (quick-diag, `--buffers vram --compare --skip-clamps`, median of 7, same exe, card lock held): 18.47 -> 17.29 ms (**-1.18 ms**), 192 clamp passes and 4,142 executions read the kept results, picture the same bytes as the presented one (blake3 58c417dc0a39a5dc, all 7 loops, both sides).
- **Why CLAMP_SKIP lost live** (+1.85 ms card, co2-pm1): each execution after a shader write got a buffer barrier of ours (960 a frame against 130 clamp passes, which a batch shared). The title had already asked for that wait: the shapes of its barrier groups in the old logs include buffer barriers with sync all-shading to execute-indirect and access unordered-access to indirect-argument (4 shapes, 10 to 11 sightings each). We turned them into one global unordered-access barrier, which does not publish a write to the command processor's read; that is the hang of co2-ab2 (inferred, not dumped).
- **Built, `VICTORY_CLAMP_GONE=1` (off, live with `VICTORY_AB`).** A title group whose waiting barriers are all buffer barriers, one of which names indirect reads, is recorded as buffer barriers on the host copies with the title's scopes (what `BARRIER_PRECISE` does, for these groups only; one barrier for one global, count neutral). A call that also waits for textures or globals keeps its global wait and gets the naming buffer barriers beside it (extra). The list notes which copies were so named (`State::named`); an execution of one record on a noted copy reads it where it lies and records nothing; any other is clamped as before. A noted copy is forgotten at a copy into a title buffer and at the list's reset (a later barrier that names it for something else does not forget it: the title must name the read again before it reads the arguments again). Needs enhanced barriers (checked; off without). The clamp stays in the quiet window of CLAMP_SKIP (pipelines being made, 20 s after).
- **Not verified.** The replay cannot show this live cost: it plays our host lists, not the title's barrier words. The bound above has no extra barriers; the switch adds one only for calls that mix textures or globals with the naming buffer barriers. Unknown until a run: how many title calls name indirect reads, how many of them mix (stats line "title barrier groups made buffer barriers that name indirect reads"), how many executions read straight against "for a copy the title's barriers did not name". Trust: the title writes arguments with a shader only after a barrier of its own that names the read (as it must on the console).


### The flight recorder's own cost (3/12, from run fl3-1203-1203-0108's lines and two microbenches)

The run's lines: about 1,000 events kept and 10 sends a frame in the world (318 in the load, 1,180 at the busiest). Spans: 14 ns when too short to keep, 21 ns kept (`flight::tests::the_record_path_costs_little`): 1,000 kept is 0.02 ms a frame. The card's stamps were the cost: `stamps::cost::stamps_cost` (ExecuteCommandLists of an empty list, with and without the stamp lists, this PC, quick profile) gave +10 to +23 us for two lists and +15 us for one behind (noisy; 7 to 15 us a list). At 10 sends a frame two lists a submission are 0.1 to 0.23 ms a frame on the sending thread: over the 0.1 ms budget. Cut: one list a submission (the one behind; the start is the send time or the end of the one before) and only one frame in four stamped (`VICTORY_FLIGHT_CARD_EVERY`, default 4): about 0.025 ms a frame. The 1 s line now says the recorder's estimated CPU a frame from these costs, and the spans too short to keep. Not measured in a run: the sum.
## claude/tables-inplace: tables with constant buffers kept in place (3/12, code and a harness, no game run)

- **Premise that does not hold on this PC.** The design (c) of `claude-phase2-xlate-findings.md` reads constants through raw twins (port 5). Every log of this PC says `raw_twins=false` (host view heaps hold 1000000 views, reported=1000000: fl3-1203-1203-0108, stack5-1203-1202-2349, runs of 27/11); the twins need 2^22. So port 5 reads no table constant raw here (`constants_raw` needs `raw_views() != 0`), and the nz-p5 run changed root constants only. What the card can read in place on this host is a constant buffer view of the host copy, which starts on 256 bytes; the title puts its constants on 16 (7 sites pass the literal 16, nativize-design 1.1).
- **Built, behind `VICTORY_TABLES_INPLACE` (off, live with `VICTORY_AB` in ab builds):** a table with constant buffers is not made afresh when every constant of it lies in title memory read in place or in a host copy in the card's memory and (no twins) on 256 bytes of the copy, no computed slot, and no write of the list touches it: the slot of the title shows the view (`HostHeap::mirror`), the draw refreshes the range, and the table is bound at the title's slot numbers. With twins (another host, with `VICTORY_PORT_CBV=1`) the same path reads the slot's raw twin, on 16 bytes. Writes: one recorded before the draw sends the table the old way (`note_inplace`); one recorded after it flags the list (`Deferred::inplace_hazard`) and `thin.rs` translates the recording anew with the switch vetoed (needs `THIN_VERIFY`, on). What the other lists of a submission, the shaders' declared writes and flights do to a noted constant is counted by the same tests as `card_steps::views` and must read 0 (stats line, "in the way").
- **Stats line** (target `victory_gpu::frames`, `port_cbv::inplace_line`): the title's constant views by alignment (16, 256, whole 256s, padding); tables kept in place, constants, refused by reason (not a constant view, not in place or card copy, no twin, not on 256 bytes, written over or too many), lists translated anew, constants in the way. `VICTORY_TABLES_INPLACE_CENSUS=1` writes it without the switch: the first number to read is how many constants lie on 256 bytes.
- **Harness (cbv_tests.rs, ignored tests, quick profile, ab feature, hardware, card lock held):** `table_kept_in_place_reads_the_bytes_of_its_slot` (the dispatch of a real GPU reads A and B through the title's own slots, 0 made afresh, the bytes are those of each slot), `a_write_over_a_constant_buffer_read_in_place_is_noticed`, and the old three gates pass with the switch off. `tables_in_place_cost_of_a_table`: `State::tables` of 700 tables, slots rewritten each round, caches trashed between rounds, afresh (veto) against in place, rounds 2 to 9, three processes: 1 constant and 0 views 0.35 against 0.62 us a table; 3 and 0: 0.86 against 1.89; 2 and 6: 1.82 against 1.84; 2 and 10: 2.58 against 2.26 (-12 %). A thread alone, warm, no lock contention, no `make_listed_with` cold lookups: the real tables cost 7.7 us each (62 % of 85-95 ms over 7,236 tables), so this harness reads the in-place path only: about 0.65 us for each constant (view lookup, `mirror`, `note_inplace`, refresh step) and as little as table_entry for the rest. It does NOT show the 28-42 ms of the design: the harness has no cold memory and no six threads. Verdict: in the harness the switch is slower for a table of constants alone (0.35 to 0.62 us, 0.86 to 1.89), equal at 2 constants and 6 views and 12 % faster at 2 and 10, so it pays only through the entries that are not constants, and what it frees on the real threads (cold memory, six threads, locks) is not proved. Measure first: the census line and the A/B.
- **What would make it pay (not built):** the title's 8 alignment immediates (nativize-design C, the allocator's `align` 16 to 256, loader patch with title facts outside the tree) would put every constant on 256 and every table in place; only after the census says what share is on 256 already.
- **Coverage census (3/12, after fl4: 177 straight, 4,135 unnamed, 36 naming groups a frame; no run since).** The unnamed are now told apart in the stats line of `indirect::straight`: no barrier ever named the copy; named in another list; named here and ended by a copy into it; and the naming barriers left global for want of bytes, for an overlapping buffer or window, or for no host copy. The blanket forgetting at every in-list copy is gone (`State::copied_into` forgets only the copy copied into). Candidates read in the code, not proved: a naming barrier whose buffer overlaps another (`shadow::title_cover` answers Unknown, the call stays global and names nothing); the producer's barrier in another list of the submission (lists of one submission go in one ExecuteCommandLists, so no note may cross them); arguments no barrier of the title's names because no shader writes them. The census tells which; none is widened before it does.


### The sweep off the submitting thread (3/12, branch `claude/submit-path`, compiled, not run in the title)

Source: the "flight pole" lines of run fl4-1203-1203-0145 (124 seconds, load included), the span with most own work of `victory-submit` in the slowest frame of each second. Sums of the named spans: "sweep: idle host textures" 118.4 ms in 13 seconds (10.4 at most), "sweep: residency and idle lists" 74.7 in 3 (55.5), "sweep: the pools' room" 25.2 in 3 (23.4), "submit: asking the write watch" 20.3 in 3 (7.0), "a copy's refresh" 36.7 in 4 (16.7). Waits of the presenting thread: "waiting for landings: title memory read" 272 ms in 11 seconds (the card's own run, rule 2), one wait for flights it reads from 21.6. So the once-a-second sweep is the largest own span of the submitting thread in the slowest frame, and it falls in one frame a second.

`VICTORY_SWEEP_WORKER=1` (off, `toggled_off!`, so `VICTORY_AB=2,VICTORY_SWEEP_WORKER` works): the six parts run in order on a thread `victory-sweep`; the line posts and goes on. The parts already race the six list threads (tables held alone by count under their own locks, `retire` waits for the submissions begun), nothing moves toward the card. Out: a sweep still at work when the next second's comes (counted), and with `POOL_RELOCATE` or `SWEEP_SLOT_SHOWN` on (slots in use). Replaces `SWEEP_ASIDE` (parts 4 to 6 only, flipped with two other switches, hang in loading, never run alone). Stats line: "sweep worker (VICTORY_SWEEP_WORKER)" every 30 sweeps. Not done: the write-watch ask, the copy's refresh and the landing waits: their switches (`ASK_*`, `FRONT_AHEAD`, `WRITES_FRONT`, `REFRESH_PIECES`, `WRITES_BESIDE`) are in tried.md as flat or worse, they are 3 and 4 seconds of 124, and the landing wait is the card's run.
- **Second widening (3/12, after fl5: 175 straight; unnamed: never named 2,282, named in another list 1,541, overlap 56; no run since).** Built: a copy whose host buffer has no unordered access (`Shadow::shaders_cannot_write`; no shader can write it, whatever is declared later, so no race) is read where it lies with no note and no barrier, while copies arrive by the up queue and none is recorded in place (`host::copies_arrive_fenced`). The stats line tells how many straight reads that is, and splits the clamped reads on copies shaders can write into those none was declared to write yet and those one was. Not built: the carry of a note across the lists of a submission. The lists of one submission are translated at the same time on several threads, before or after the title submits and again if a descriptor changed, so no list knows what an earlier one named when its execution is translated; and `written`/`declared` are set as lists are translated, so a clean claim on a copy shaders can write may be wrong by the time the submission is whole. A true carry needs the lists of a submission looked at together before their executions are translated, or a list translated anew when the submission is whole, which `thin::Recording` cannot do once it is done and has given its words back. The census says how much waits for it: the named in another list, and the part of the never named on copies shaders can write.
- **Alignment patch, `VICTORY_CB_ALIGN256` (off, read once in `apps/victory/src/run.rs`; `victory_loader::cb_align`, 4/12):** the title's seven constant block callers asked its bump allocator for 16 bytes of alignment by an immediate; with the switch each immediate is 256 (the title's facts: `cbalign.N.window/imm/bytes` in its folder; the bytes are compared before the write). Read in the title's code: the allocator rounds the block's start down (top-down) and takes the padding from the chunk's room (`left -= top - start`), a full chunk asks a new one; the size, chunk size and count (runtime configuration words, never immediates at the pop), the offsets the title stores (bytes from the chunk base, 32 bits, never divided) and the size fields (`size>>4`, `(size+15)&~15`) do not depend on the start's alignment; the title has a 256 request of its own at one site. The table allocator asks its record size (32) and the node allocator 8: not changed. Two method table entries reach the same bump with a caller's alignment: not patched; the stats line says what stays off 256. Cost: about 640 KB of padding a frame in the title's chunks (the census's rounding of sizes is the same order). Not run in the game.
- **Refusal census:** the stats line now counts each table made afresh once, by its first reason: no host heap, sampler heap or table off 32 bytes, a shader that picks slots by a number (`group.indexed`), no name of its slots, slots past the host heap, or a constant buffer refused (then by the constant's reason). The 12,000 refusals of fl5-1203-1203-0157 that no constant reason explained were counted per draw and per group without a reason: they were the group-level ones above (not measured which; this build prints it).


## Store marks, second widening (claude/marks-wide2, 3/12)

Live census (fl3-1203): 3,621 pieces a frame whole for "a view the marked program stores through was not found" (one compute program on the heap copy: 2,913), 1,200 for a view chosen by control flow or a computed index, 192 for a view not at a fixed table entry, 59 typed root view, 28 indirect jump.

The log has no line for a draw that is not covered (`E-GPU-STORE-MARKS-BINDING` is said for covered draws only), so which binding of that program fails is not shown; it is not proved. What the code says: `resolve_marks` gave up on three things that cost no mark. A binding through which the draw declares nothing (a table entry with no buffer view, a view `buffer_copy` finds no copy for, a root view `find` finds none for: `readable_now` asks the same calls) cannot leave a piece unmarked; a copy with no place in the marks' space is declared whole or not read (`marks_plan::declared`). Both are now bound with the words that send marks past the buffer, and the draw stays covered. A binding that is found and has no place in the marks' space, or a typed view with no element size, still fails, and now says why: the census reason is that text, and with the census one `E-GPU-STORE-MARKS-UNRESOLVED` line per (program, binding) names it. If the fix did not take, the next census line has the real reason.

Computed-index class: of the 5 translator programs unmarked for it, all are a phi of descriptors (the ped skinning programs), not a per-lane fetch. `mark_words` joins the origin and skew words of each choice with phis at the same join and edges as `descriptor_phi` (and a select of two), so the store marks through the view it stores through. Offline: no phi program is unmarked now, validator errors unchanged (the same signature and group-memory ones). The per-lane fetched, lane-mask and lane-phi forms (a view picked from the heap by a per-lane index) remain unmarked: they need a table of mark words by heap slot or a directory by title page, which is not built.

Gates: build quick ab, clippy -D warnings on victory-shader, victory-gpu, victory, marks tests (9 passed), policy. Not run: the game.
- **Host heap wall (fl6-1203-1203-0213, read in the code and the log, 4/12):** the driver reports 1,000,000 as the largest view heap (`MaxViewDescriptorHeapSize`, ResourceBindingTier 3 does not lift it), so the host heap cannot be as big as the title's 1,245,184 slots (38 MiB of its frame allocator, the same memory its constant blocks and tables are carved from, in chunks of 8192 slots). The launcher gives 524,288 of the host's slots to the dynamic (fresh table) block, so title slots from 500,000 up read the null slot and a table there is made afresh (9,963 of 12,412 refused tables). Raising the heap is not possible; the title's slots map to the host's by index everywhere (made records, strides, buffer notes, shaders that index by number), so a chunk remap is a change of every one of those, not built. What can be done now: the dynamic block need not be 524,288 when tables are kept (`VICTORY_DYNAMIC_SLOTS=262144`, its floor, gives the title 737,855 slots, 59 %); the stats line now prints where tables lie (bands of 100,000 slots, chunks seen), to tell whether the title's working set fits.
- **Other constant allocators:** the seven callers cover about a fifth of the views (1,183 of 5,646). `VICTORY_CB_ALIGN256=2` patches the allocator itself (a stub of ours: a request of 16 becomes 256, the line's other work unchanged), so the method table callers and the second queue are covered too; the stats line names the title's code (return address in its image) that made the most views and how many of them lie on 256.

- **Third widening (3/12, after fl5; not run since).** The D3D12 enhanced barriers spec says "D3D12 requires a full finish and flush of all GPU work at ExecuteCommandLists completion" (DirectX-Specs, D3D12EnhancedBarriers.md; the Learn page on resource barriers has no sentence on it), so a write of an earlier submission is visible to indirect reads of a later one with no barrier. Within one submission the title must have a barrier between a shader's write of arguments and the read, in the queue's order, in whichever list; the queue's order is not a list's. Built: an execution on a copy that a title barrier named for indirect reads in any earlier list or frame of this process (`straight::ever_named`) is read where it lies, for lists of the direct queue (the compute queue's order with it is by fences); the census says how many (`carried`). The title barriers that name indirect reads and are no buffer barrier we can make (a global group; a buffer with no known bytes, an overlapping buffer or no host copy) are now made one global enhanced barrier (`Rec::global_indirect_barrier`: all work finished, writes of shaders and copies visible to indirect reads), counted as "made one global barrier for the front end". Assumption, not proof: the title names a copy for every shader write of it that an execution reads, if it ever names that copy. A copy named in none of these ways, and shaders can write, stays clamped. The joint step at the submission that the coordinator proposed was not built: recording both forms cannot save the card time (the clamp's own waits and state changes are not predicated away), and a list cannot be translated anew once the line has it.

- **VICTORY_CLAMP_CARRY=1** (off, read once) now holds the carry of the third widening; the global enhanced barrier for unresolved naming calls stays under CLAMP_GONE.


### The submitting thread's chain, read from its stacks (3/12, branch `claude/submit-chain`, compiled, not run in the title)

Source: `us1-1203-1203-0229` (sampled stacks of `victory-submit`, 72 % running, 28 % waiting) and the frame lines of `stack5-1203-1202-2349` (that thread worked 19.0 to 19.7 ms of each frame, 62 submissions in 9.6 groups; fork-joins: it worked 7.42 ms before the join and waited 3.24 ms at it in 65 calls; the take out of the CPU sides runs on the send thread, 2.74 ms in 8.6 calls).

- **The write watch cannot be asked in parallel (microbench, 3/12, PC free, `GetWriteWatch` with reset, 274 askings over 873 MB a frame as the live line says, 2 GB write-watched region, 10 writer threads at 300,000 pages a second).** One thread 0.91 ms (p50), two 0.84, three 1.18, four 1.27, six 8.78 (p90 17.2), eight 21.6 (p90 44). With no writers: 0.59, 0.63, 0.73, 0.86, 0.84, 0.76. With three writers at 40,000 pages a second: 0.89, 0.65, 0.73, 0.87, 0.97, 0.99. The kernel takes the askings one at a time (and the flush of the pages it resets reaches the other cores): helpers add nothing and with enough of them cost far more. Rejected: asking in shards on helpers. (The live asking is 2 to 3.3 ms a frame against 0.9 here, with many more threads running; the split is 7.9 % of the samples in `ask_ahead_held` runs, 5.8 % in the lone ranges of `ask_once`.) The source of the bench is in `<data dir>\rea\wwbench-main.rs`.
- **The re-asks are real groups, not waste.** 8.7 to 9.6 submissions a frame ask once each; a cut (`cut_for`, `group_reads`) is decided before anything of the submission is done (`submit_cut`, "so that a cut leaves nothing to undo"), so the second piece's asking covers the second piece's ranges only. Asking ahead for the next group is `FRONT_AHEAD` (+0.3 to +0.6 when the cores were the limit), not repeated here.
- **The wait for the send thread is one site.** `send_thread::wait_taken_at` is 4.1 + 0.6 + 1.25 % of the samples; in `stack5` the stats line says the waits are the look under flights (site 1, `wait_placed`): 2.1 to 2.2 waits and 2.1 to 2.5 ms a frame, steps 0.0, a submission preparing its own 0.0. It waits for the takes of every tail handed over (about 0.6 ms of send-thread work each, behind the jobs queued before it) so that the puts of copies done at their place ([`place.rs`], `PlacedBehind`) are in the references.
- **Built: `VICTORY_PLACED_PRECISE=1`** (off, `toggled_off!`, live with `VICTORY_AB=2,VICTORY_PLACED_PRECISE`; `host/placed_wait.rs`). The wait is made only for a put that can meet this submission: into a copy shaders can write (`!shaders_cannot_write`), or into bytes inside a span of this submission's refreshes (`Batch::spans`, the per-copy union of every refresh of its lists, title addresses), or into pages seen at another address (`elsewhere_of`); and then only up to the tail that holds that put (`wait_taken_upto`), not for all tails. Otherwise no wait. No byte moves differently, the puts keep their order on the send thread. Why the picture holds: a put writes one range of one copy's CPU side; what this submission does after the wait with a CPU side is refresh it and look at it under flights (both inside its spans), snapshot and compare a copy shaders write (excluded), and take it by its own tail (behind the earlier tails on the one send thread). Registry kept with the switch off, so flipping it live never meets an unknown put. Stats line: "waits for the copies put in lists, made to the point per frame" (waited n, ms; left out n; puts looked at). Gain: not measured; at most the 2.1 to 2.5 ms of the wait, and none for the part of it where a put does meet the spans. What would show it wrong: a copy of the title's destination read stale for a frame (absent.py counts, constants flicker); the "left out" count with a rising count of `E-GPU-*` copy-back warnings.
- **Not built, with the reason.** The join wait at `refresh_front` (12.5 % of the samples, the tail of the helpers) and the 4.5 % of `NtAlertThreadByThreadIdEx` (waking them): `VICTORY_WIDE_SPIN` and its live arm `VICTORY_WIDE_SPIN_ON` already exist (0 by default; 200 us when on), an A/B pair of its own. `victory_safe_copy_at` 6.7 % is the bytes themselves.


### The refresh at a list's close (3/12, branch `claude/submit-chain`, compiled and microbenched, not run in the title)

`VICTORY_WARM_AT_CLOSE=1` (off, `toggled_off!`, live with `VICTORY_AB=2,VICTORY_WARM_AT_CLOSE`; `VICTORY_WARM_THREADS` 1 to 4, 2; code in `host/front_ahead.rs`, `warm_post` from `HostList::summarize`): when a list closes, its summary is queued to threads `victory-warm-N`, which bring the copies it refreshes up to date (one standing asking for the list's ranges, a look at the memo, `Shadow::front_update` of the spans with something new), as `bring_up` does. What differs from `FRONT_AHEAD`: it starts before the title submits, and it marks nothing done (`Early::set` is never called), so the submitting thread refreshes every span as before. Rule 1: what was refreshed early is not trusted; the submission's own asking finds, per page, what the title wrote after (the kernel's watch is reset by every asking), and the refresh copies those pages only. Rule 3: a byte the title writes after the close moves twice, the ones it does not write move once. Left out as in `bring_up`: copies shaders were ever declared to write, in place, arenas, ranges flights in the air write, ranges the list's own steps give; also a range a put of a copy done in a list may still write (`placed_wait::pending_meets`). Lists wait at most 64 in the queue, older ones are let go. Stats line: "refreshes at a list's close, per frame".

Microbench (`host::refresh_tests::warm_refresh_microbench`, ignored, `--profile quick`, the real `Batch` refresh on its helpers, 600 synthetic copies of 256 KiB in 150 MB of write-watched memory, 30 MB written in 4 KiB pieces a frame, PC free under the card lock; the copies are compared with title memory at the end and agree): the submission's refresh, p50 / p90 ms: cold (all writes before the submission, as now) 1.54 / 1.66; warm with 0 % of the writes after the close 0.17 / 0.18, 10 % after 0.44 / 0.45, 50 % after 0.93 / 1.00, 100 % after 1.54 / 1.70. So the submission's part falls with the share written before the close; the other part is moved to the warm threads (about the cold figure in thread time, plus one more kernel asking per list). Not known: that share in the title (the constants are written while recording, before the close, by the title's bump allocator; not measured), and what the extra askings cost the other threads' flushes (the bench above: askings do not scale).

**Can the per-frame asking shrink by watching less?** Not with what is proved. The asking walks 873 MB for 1,561 pages found (0.59 ms of the 0.9 in the bench is the walk with no writes, the rest is the flush of the tables found written). Most of the range is the 174 MB heap, one copy: R2 (title CPU constants, written, must be watched), R3 and R4 (shaders write them; fetched 1.2 to 1.4 MB, landed 0.06 to 0.08 MB a frame; memclass-writers.md: the CPU writers of R3 are not identified, R4 is GPU-written). A watch skipped over R3 and R4 would save at most the walk of them, some 0.4 to 0.5 ms, and only if no title CPU code writes them, which is not shown; our own landings write their pages and are found by the asking, so skipping also needs them told (`wrote`). What would settle it: a per-region count of the pages the asking finds (R2, R3, R4, other copies), which does not exist yet. Copies only the card writes and nothing of the title's CPU reads or writes (card-only) are not refreshed from title memory at all; the ranges of such copies in the asking come from their spans of refreshes, and a copy shaders write is refreshed around the ranges learned written (`front_update_partly`), so the census should first count how many of the 873 MB are in copies with `Shadow::written` set.
## claude/card-budget: the card's time split on a fresh capture of main, and VICTORY_CLAMP_RANGE (3/12, replay only, no live run of the switch)

**New capture.** Recorded 3/12 on main 14215f48 (quick-diag build, `VICTORY_RECORD_STREAM=1`, `VICTORY_NO_WATCHDOG=1`, `VICTORY_RECORD_AT=125`, launcher defaults, the street save): 71 submissions, 336 lists, 35,732 resources, 1,282 pipelines, 2,948 MB of the card's memory, 12.7 s standing. Replay picture the same bytes as presented. It holds the store marks, the loop exit, clamps gone and the carry, which capture-3 (2/12) lacks: use it for anything about our own passes.

**Where the card time goes (replay, quick-diag, card idle and awake, card lock held, `--compare`, median of 21 loops, same exe, picture the same bytes as presented in every arm).** Base as recorded 15.73 to 15.76 ms; with the layer's PC-to-card copies read from the card's memory (`--buffers vram --only-buffers "name=bytes a submission sends up"`, the replay's model of the up queue, which the recorder turns off) 15.00.

| arm | ms | against its base |
|---|---|---|
| `--skip-clamps` | 15.23 | -0.50 |
| `--skip-hash-passes` | 15.32 | -0.42 |
| both | 14.93 | -0.80 |
| both, fair base | 14.23 | -0.77 (base 15.00) |
| `--no-barriers` (every unordered-access barrier, the title's too: a bound, not a cut) | 14.60 | -1.13 |
| `--merge-barriers` (661 calls joined to the one before, round trips of a state cancelled) | 15.55 | -0.21 |

By kind (detailed timing, 9 loops, 17.38 ms: the timestamps add about 1.3): dispatches 4.68 (1,347), indirect mesh draws 2.84 (2,511), indirect dispatches 2.77 (1,061), draws 1.97 (778), PC-to-card copies 1.13 (263, ours; on the up queue live), texture copies 0.74 (218, the title's), indirect draws 0.53, barriers 0.42 (2,390), our argument clamps 0.38 (108 passes), our compares 0.35 (552), texture copies to the PC 0.25, whole-resource copies 0.16. Gaps: 0.36 ms between submissions, 0.20 for copies standing for CPU writes. Against capture-3 the compares fell 1.72 -> 0.35 and the clamps 0.68 -> 0.38 (store marks, clamps gone, carry); the copies are bus-bound (20.6 MB a frame in 346 copies, 13.0 MB of them into the 174 MB heap buffer, 18 GB/s).

**Ours and the title's.** On the card live our own work is now the compares 0.35 + the clamps 0.38 + the barriers beside them (about 0.2) = under 1 ms, 0.8 as measured by the arms above; the sends are on the up queue. The title's work is 14.2 ms of the fair 15.0 (idle gaps 0.4 included). The live card busy p50 is 17.07 (mn2-1203-1203-0233): about 2 ms of it is not in the replay (the present and the upscaling, texture uploads, the up queue's copies, clocks). Cutting every remaining pass of ours cannot take the card under 15.5 alone.

**The title's programs.** The top 12 rows of the detailed list are 2.9 ms of 15; past the first five the list is flat (0.04 to 0.14 ms each over 70 rows; 8,000 commands a frame at about 2 us each). By DXIL read from the capture (dxc -dumpbin) against the translator's IR instruction count of the console program: 3.0 to 3.4 DXIL instructions per console IR instruction (the lighting compute 9,764 against 2,959, a pixel program 15,305 against 5,115, the largest compute 17,595 against 5,997), 15 to 24 % of them selects (the legacy-multiply guard and lane predicates), no half precision, no group barriers, 35 to 73 wave and quad operations in the big ones. That is the translation's shape, not extra work the card does: the DXC optimiser took 11 % of the lighting program's text for 3 % of its time (np-gather) and the driver compiles it back. What cost real time in the translation was the loop guard's spin (c4183d3c, taken out by `VICTORY_LOOP_LANE_EXIT`, on) and the lighting program's real march loop (lanes loop 64 to 255 times, a tail of 30 slow waves of 598; not a spin). Nothing left among the top 12 scales with a cap or a lane count.

**What the live line of this run says about the clamps** (the run that made the capture; per frame): 3,797 indirect executions, 1,689 read straight (1,512 of them by the carry), 2,108 clamped, all with "no barrier ever named the copy"; 57 title barrier groups naming indirect reads were left global because another buffer or a window overlaps their buffer, 89 became one global barrier for the front end. In the recorded frame the clamped executions are 2,200 of 3,926 (108 clamp passes, 44 scratch buffers), the straight ones 1,726; every title transition into the indirect-argument state in the host lists is on one of our scratch buffers (216), so the title names indirect reads by enhanced barriers only.

**VICTORY_CLAMP_RANGE=1** (off by default, read once, `VICTORY_AB=<s>,VICTORY_CLAMP_RANGE` in an `ab` build; needs `VICTORY_CLAMP_GONE`). A title barrier that names indirect reads on a buffer no single host copy covers (`shadow::title_cover` says unknown: another buffer or a window overlaps it) already becomes one global barrier that publishes every earlier shader write to the front end, and names no copy, so every execution after it kept its clamp. With the switch such a barrier also notes its title address range in the list's state (`State::name_range`), and an execution whose record lies inside a noted range reads it where it lies, as one on a named copy does. The barrier is the same one as before: nothing is added to the card's work. A title barrier on the same buffer that names no indirect read, a copy into the range, and the list's reset end the note; with `VICTORY_CLAMP_CARRY` the ranges last across lists and frames as the copies do (`indirect::straight::ever_range`). Trust: as for the notes by copy, a shader write into a noted range after its barrier and before the read, with no barrier of the title's between, would be a race on the console too. Stats line (`indirect executions that read the title's records without a clamp`): the new tail gives the executions read straight on a range, and the clamped ones that came after a global title barrier in the same list (what a note of "everything" would take; not built).
- Bound in the replay: `--skip-clamps` -0.50 ms (-0.56 in a 9-loop run), picture the same bytes as presented; `--images` (511 textures): five base runs give a noise set of 43 files that differ from the first; two runs of `--skip-clamps` differ in 36 and 43, none outside it. The bound is the whole of the 108 passes; how many of the 2,108 the switch takes is only known from the live line.
- Not verified: the live effect (the replay plays the host lists, not the title's barrier words), that the 2,108 clamped executions follow the unresolved naming barriers (inferred from 2,108 never-named against 57 unresolved groups and 89 globals a frame), the picture (absent.py and the video).
- Gates: build quick-diag and quick `ab`, clippy -D warnings on victory-gpu, 19 enhanced-barrier tests, policy.

**Not built, with the evidence.** Merging adjacent barrier calls on the host lists (813 of 2,390 are adjacent behind only state commands; the replay joins 661, -0.21 ms, exact because it only joins calls with no work between and cancels round trips of a state): an edit of the recorder of every barrier call, 0.2 ms; a candidate only after the clamp work, since most round trips are the clamps' own scratch transitions. A fusion or port of any one title program: the largest is 0.93 ms and a skip of it bounds -0.3 (claude/long-dispatch).

## Submit thread: exceptions, allocation, write-watch walks (claude/submit-chain, 3/12)

- **The 4.6 % "RtlRaiseStatus" is not exceptions.** Every stack under it ends in `NtAlertThreadByThreadIdEx` (a thread wake) called from `shadow::wide` (fork-join wakes of the helpers: fill_now 1.74, refresh_front 0.93, refresh_textures 0.76, each_under 0.50). It is a symbol mislabel of the wake call. No read on the submit thread faults every frame; the fault-safe copies that do fault are counted by the port-guard line (249 faults a frame, on the renderer threads, not the submit thread). The cost is the wakes: `VICTORY_WIDE_SPIN_ON` and `VICTORY_WIDE_JOIN_ATOMIC` already exist for it.
- **Allocation churn:** the realloc stacks seen are `take_along` (0.63 %, a joined submission grows its list vectors one push at a time, and each list moves its whole host side), the rest is spread. Pure refactor: `take_along` reserves room for both vectors before it extends them. Not measured live; the gain is bounded by the 0.63 %.
- **Write-watch walks:** 8.7 submissions, 274 askings and 873 MB a frame is about 31 askings and 100 MB for each submission. `gather_ranges` already hands the kernel only that submission's own ranges, so the sum is the overlap of submissions on the same big copies, not 873 MB each. Offline bench (1 thread, no writers): 873 MB in 274 askings 0.60 ms p50, in 30 askings 0.44 ms; 100 MB in 274 0.13 ms. So the call count costs less than the pages walked; the live 2.2 ms is the hypervisor's TLB flush per written page table. A walk cached for the frame and split by submission is not allowed by rule 1: a write between two submissions is seen only by a new walk of the later one's ranges, and RESET clears what the first walk saw. Nothing built.

## Two-stage submit lane: the hazard set and what the model says (claude/submit-chain, 3/12, not built)

The design exists already as `VICTORY_PREP_WORKERS` / `VICTORY_PREP_MODEL` (host/prep.rs, section above): tickets, a number per preparing (`shadow::Prep`), askings beside each other (`watch::alongside`); the dispatcher is not written. Its model replays the measured sections with the overlap a second lane gives: asking and refreshes ahead of the steps overlap the group before, everything else is one chain.

- **Model, ct-sec1-1202-1342 (66 frame lines with >10 ms of preparing):** 18.4 ms of the line serial, 17.8 with 2 workers, 17.8 with 3: 0.6 ms a frame at most. All 650 frame lines of seven older runs with >10 ms: 31.6 serial, 31.2 with 2 workers, 34.5 with 3 (the 3-worker number includes the 35 % dearer shared pool).
- **Why so little:** of 9.8 groups a frame only 1.2 are admitted beside the one before; 7.3 are "another queue" (compute) and 1.3 read what the one before writes. Sections, ms a frame: head 1.27, asking 2.94, stale 1.31, refreshes 5.40, steps 4.07, declares 0.10, send 3.09. Stage A (asking + refresh, 8.3 ms) is the part that could overlap, but only for the 12 % of groups that are admitted.
- **Hazard set of stage A of k+1 against stage B of k (from submit_cut and prep.rs):**
  1. The asking of k+1 may start only after the title submitted k+1 (rule 1) and after the asking of k has returned: both RESET the write watch on ranges they share, and the journal (`Notes`) hands each write to one asking. The numbers come from one dispatcher, in group order.
  2. A refresh of a copy by k+1 follows the refresh of the same copy by k (`Shadow::update` writes the CPU side and the reference), and it skips the ranges k's shaders are about to declare (`run_deferred` / `Shadow::writing` at the steps, T-B): "virtual declares", not written.
  3. The plan of card steps of k+1 reads the flights k puts in the line (`late_blocked`, `line().written`): it follows the send of k (`send_late` puts the flight in the line after `submit_cut` returns).
  4. Title-memory bytes that tails of k take later (`send_thread::tail_takes`, `placed_wait`) must not be refreshed over by k+1 before k's put: the stale look and the wait for the send thread stay in stage A of k+1 and use k's tail.
  5. What reaches the card keeps the line's order: only stage A moves to the second lane, the send of k+1 waits for the send of k (the ticket T-D).
  6. Another queue (compute), a wait not met at the join, steps that write title memory in either, reads of what the one before writes: not admitted (the static test of prep.rs); this is 88 % of groups.
- **Verdict: not built.** The ceiling is 0.6 ms a frame on the model's own sections, against four prerequisites not written (virtual declares, flight-aware plan, send-ordered flight, dispatcher) in code that is the one place the submission lock protects. Measure first: widening the admission (compute queue, reads) is the only lever, and it needs the hazard 6 proof per case. The 85 % busy submit thread is the chain of steps, declares and send (7.3 ms) plus the head, which do not overlap in this design.

## VICTORY_PREP_OTHER_QUEUE: the admission test without the queue rule, and the ceiling (claude/submit-chain, 3/12)

Off, read once, model only (`host/prep.rs`, `judge`): a group on another queue than the one before is judged by the other tests (a join stop at a value or fence wait, a present between, refreshes to come, steps that write title memory in either, reads of what the one before writes). Why the queue itself is no hazard, from the code: `submit_cut` runs the lists of every title queue on the one host queue (a compute queue of its own only with `VICTORY_ASYNC_COMPUTE`, which a dispatcher refuses); the asking and refresh of a group are decided by its lists' ranges (`written_ranges`, `blocked_by`), never by the queue; what a queue adds is the order a fence gives, and a wait on a value the group before signals is the join's stop and stays a refusal, while a wait already met, or on a signal sent after the group before's card work, touches nothing the asking or refresh reads. The model now prints a second line, "prep model with a group on another queue judged by the other tests", with the admitted and refused-by-reason counts and the 2- and 3-worker times of that rule, whatever the switch says; with the switch on the first line uses it too. Nothing is prepared beside anything yet: no dispatcher.

Ceiling, from the section totals of ct-sec1-1202-1342 (the logs keep sums, not groups, so the stream is replayed with the mean group, refused groups spread evenly, `makespan`'s own chains): 18.4 ms of the line serial; 16.5 with the 1.2 of 9.8 groups admitted now; 10.1 with 8.5 admitted (the 7.3 queue refusals all pass, the 1.3 reads stay) and 2 workers, 11.7 with the parallel parts 35 % dearer; 7.7 and 8.9 with 3; 9.1 / 10.6 with every group admitted. The chain that does not overlap (head, stale, steps, declares, send) is 9.8 ms. The split of the 7.3 over the other tests is not in the logs: the new line gives it on the next run with `VICTORY_PREP_MODEL=1 VICTORY_PREP_OTHER_QUEUE=1` (a model run, no A/B of the frame). The ceiling leaves out the gate hand-overs (about 0.4 ms) and the helper pool the two lanes share.
## claude/card-live: the card's live time told by kind, and the present's clear (3/12, compiled, no run)

- **Question.** Replay of the current frame is 15.0 ms of card, live MsGPUBusy p50 is 17.07: about 2 ms exist only live.
- **What the flight line says now (always on, one frame in four stamped, `VICTORY_FLIGHT_CARD` and `_EVERY`).** `card X ms/frame (n submissions: title lists a, title compute queue b, own lists (present) c, our sends d, fetch e), of which DLSS f ms (n timed) inside the title lists; g ms/frame idle between sends`. Every send on the direct queue now carries its stamp, so the stamps cut the queue into windows and what is left between them is idle. Kinds: title lists (with our compares and copies inside them), title compute queue (overlaps), own lists (`Host::execute` and `execute_own`: the present's composite, panel, menu, settled copies), our sends (`card_before`'s own submission of host copies and compares), fetch (the relay's read-back of what shaders wrote). DLSS: two timestamps and a resolve around `slEvaluateFeature` in the title's list (`stamps::dlss_begin/_end`, a frame in four), read at the present. The 1 s dump (F10, crash, exit) has `card_kinds_ms` (five numbers in that order) and `dlss_ms` for each second.
- **Order.** A send that is not a title submission takes its stamp slot when it is sent, the title's when it is prepared, so slots are not in queue order; `resolve` now puts each batch in order of the end stamps before dating the starts.
- **Live-only card commands of ours, read from the code (expected cost, not measured live).** The present's list (`present_planes_with`): three barrier batches on the back buffer (PRESENT to target, target to copy destination, copy destination to PRESENT; the driver should merge them), a clear of the whole back buffer when the picture does not fill it (3440x1440x4 = 20 MB of writes, some 0.02 to 0.04 ms), the composite draw (one full-screen triangle, a bilinear read of the scene plane and the interface plane into the picture's rectangle, 0.05 to 0.15 ms), the panel and menu copies (only when shown). The relay's fetch: one list of copies and a signal a flight, 1.2 to 1.4 MB a frame in total (the census of `claude/native-mem`) but each a send of its own on the direct queue, with the drain a send brings (the front end waited for idle 33 to 46 % in the Nsight of the replay). The stamps themselves: a list of one timestamp and one resolve behind each stamped send, a frame in four (CPU 7 to 15 us a list). DLSS inside the title list: 0.80 to 0.88 ms (gnull1 and r8 of 2/12), which the replay has not got; the largest single known live-only cost. Texture uploads are copies recorded in the title's lists, so they sit in the title kind; the up queue and `texture/ahead.rs` run on copy queues, which carry no timestamps and are not in MsGPUBusy of the 3D queue.
- **Cut, behind a switch.** `VICTORY_PRESENT_LEAN=1` (off, live with `VICTORY_AB`): the black bars around a picture that does not fill the screen are cleared alone (up to four rectangles), not the whole back buffer before the draw writes most of it. Same picture: the draw has no blending and writes its whole rectangle. Expected 0.01 to 0.03 ms; it is here because it is exact, not because it is large. Not built, with the reason: dropping the back buffer's detour through the copy destination state (panel and menu draw into it; whether they will is known only inside their draws, and the gain is one merged barrier); a copy in place of the composite draw (same bytes); the stamps' cost is the better lever (see the run plan: `VICTORY_FLIGHT_CARD=0` against the default).
- **Gates.** `cargo build --locked --profile quick -p victory --features ab`, `clippy -p victory-gpu --all-targets -D warnings`, `check --features diagnostics --all-targets`, `cargo test -p victory-gpu --lib flight` (7 passed, 1 ignored), `cargo xtask policy`. host.rs is at 655,333 bytes of the 655,360 allowed.
- **Not run in the title.** All of it. The first line to read is the flight line of a PresentMon run.


- **Live reading of tl1-1203-1203-0334 and the marks that follow (3/12, compiled, not run).** The first line said: title lists 11.58, compute 6.11, own lists (present) 1.33, our sends 4.09, DLSS 0 timed, idle 6.73 ms a frame; MsGPUBusy p50 16.32. The same log says 33 MB a frame go up on the copy queue (8.6 submissions, 400 runs in scatters), 334 hash passes over 579 pieces and 114 hash dispatches. Those are small on the card (the copy from our buffer into the copy's card side was 0.2 ms for 76 MB; 33 MB hashed is about as small), so the 4.09 ms of "our sends" is most probably not work: the window of a stamp starts at the send or the end of the stamp before and holds the queue's wait for the up queue's fence (`slot.before_consumer`) and the drain; 33 MB over the bus at the 5.5 to 12 GB/s of this PC is 3 to 6 ms a frame, which is the size of the number. Read as a hypothesis until the marks say it. Marks (`stamps::Probe`, labels `flight::P_*`) now tell it in the flight line: "in the list of our sends X ms (copies, gather and pairs, hashes; the rest of its kind is waits before it and drains), in the present's list Y ms (composite, rest)". If X is some 0.5 ms and the kind 4 ms, the lever is the wait: bytes over the bus (33 MB, 400 runs), not any of our commands.
- **DLSS read 0 timed because the live path is NGX, not Streamline** (`VICTORY_DLSS=ngx`: `dlss::Feature::evaluate`, called by `fidelityfx_ngx`); the probe was only in the Streamline path. It is in both now.
- **The present path moved** to `host/present.rs` (host.rs was 1 byte under the policy's size limit).
## claude/list-driver: what the list threads' driver frames are, and the calls cut (3/12, compiled and microbenched, not run in the title)

- **Question.** The sampled list threads (us1-1203-1203-0229, `u-list.txt`) have a fifth of their time inside the D3D12 runtime and the driver (NVAPI_Thunk 9.2 % self, OpenAdapter10 5.1, D3D12CoreCreateLayeredDevice 4.3, D3D12GetInterface 2.1: names of the nearest export of frames without symbols). Which calls are they, what does each cost, and what can go.
- **Which calls (from the sampled stacks, our caller of each driver frame).** The driver stacks that start with a driver frame add to 9.6 % of the samples in the listed stacks; by our caller: `buffer_srv` 3.6 % (a `CreateShaderResourceView`: the chain `NVAPI_Thunk < OpenAdapter10 < SetDependencyInfo < mod+296f7 < buffer_srv` is the view, for the view and again for its raw twin; `make_twinned` 0.7 more), `State::tables` 1.5 (`mod+60706`: the constant-buffer views and the copies of the batch), `bind_inner` 1.1 (root signature, pipeline, root arguments), `indirect_arguments` 0.6, `texture::readable` 0.5, `raw_at_sized` 0.4, `listed_write` 0.4 (`mod+61b56` is the runtime's entry of both the view makers and the copies). The inclusive lines say `ListViews::build` is 16 % of the list threads' samples, of which `buffer_srv` 9.4 (driver 4, `shadow::find` 2.2 and the rest ours).
- **What each call costs here (microbench `examples/driver_call_bench.rs`, release, RTX 4070 SUPER, PC free under the card lock, ns a call, destination slots cycled over 8,192).** `CreateShaderResourceView`: buffer structured 63, raw 65, typed 67, texture 2D (9 mips) 78, null 21; `CreateUnorderedAccessView` buffer 66; `CreateConstantBufferView` 5.2; `CopyDescriptorsSimple` 1 descriptor 2.8, 8 in one call 11.7, 32 in one 45; 8 single copies in 8 calls 19; `CopyDescriptors` of 8 runs of 1 in one call 28 (so a run is no dearer than the calls it replaces; the first version of the bench allocated and showed 176, which was the allocator); a copy out of a shader-visible heap 512 (write-combined memory: never do it); `ID3D12Resource::GetDesc` 14. On the list: `SetPipelineState` 14 (same) to 47 (alternating), `SetComputeRootSignature` 5, `SetComputeRootDescriptorTable` 9, 8 root constants 14, root SRV 8, root CBV 9, `Dispatch` 58, UAV barrier 69, the lot of a dispatch (pipeline, table, constants, dispatch) 152. Six threads at once make the same calls at the same cost (view of one shared buffer 63 to 65 ns, of a buffer each 64 to 73, copy 2.3 to 8.7 on a shared heap, CBV 5): no lock or shared line in the driver for these calls.
- **What that says.** At those prices the 12,100 views and 12,100 twins a frame (live line of cl2-1203-1203-0347) are 1.5 ms of CPU, the 14,300 root argument calls 0.2 ms, the 3,700 draws and dispatches 0.4: some 2 to 3 ms of the 85 ms the list threads spend on translating a frame, against the profile's fifth. So the driver frames are mostly not the calls' own work: they are the same calls met cold (first touch of the command memory a list writes, descriptor slots in heaps that are write-combined or far from the cache), and a view costs the 140 ns the stacks give (3.6 % of 85 ms over 24,000 makers) where the bench's hot loop says 63. A call removed saves its cold price, about two to three times the table above, and only a call removed. A copy of a descriptor from a slot just made is hot (the source is in the cache, the destination the same line as the twin's neighbour).
- **Descriptors are 32 plain bytes and a copy is the made descriptor (checked in the bench).** A raw buffer view made twice in two slots, and a `CopyDescriptorsSimple` of it to a third, give the same 32 bytes; another range gives other bytes. So whatever makes the same view again can copy it.
- **Cut 1: `VICTORY_TWIN_COPY=1` (off, live with `VICTORY_AB`).** In `buffer_srv` and `buffer_uav` the raw twin of a view that is raw already (R32 typeless, no stride, raw flag; a structured view the host takes as raw is one, `raw_window`) with the window the twin would have ([`twin_window`]) equal to the view's own range and no bytes to move, is the same descriptor as the view: copied from the slot just made, not made by a second driver call. Only when the slot is in a heap the card does not see (the lists' own `ListViews`, the 12,000 a frame; the title's slots in shader-visible heaps are made as before). Same picture by construction (same descriptor bytes, checked on this driver); expected, from the stacks: 12,100 twins a frame at 140 ns cold less 5 ns, 1.6 ms of list-thread CPU a frame at most, if all twins are of raw views (the line says how many: "N copied from the raw view they repeat" in the raw twins line). The typed views' twins (a typed primary, a raw twin) are not the same descriptor and are made as before.
- **Cut 2: `VICTORY_FOUND_BIG=1` (off, live).** `shadow::lookup` is 7.3 % of the list threads' samples (self 4.1, the lines of the buffer-map walk 3.2). Its answers a thread remembers (`FOUND`, `LOOSE_FOUND`) are a direct-mapped table of 1,024 by a hash of the ask; a list thread asks about some 2,000 distinct (address, length) pairs a frame (a view each), so they push each other out and walk the map. 8,192 places (256 KiB a thread where touched). Validity is the same as before (`BUFFERS_CHANGED`, `Shadow::dead`). A new line, "asks for a buffer's host copy per frame", counts the asks answered by the table, by the window table, and by the walk: the walk count says what was left to win. Expected from the profile: up to 3 % of list samples (2.5 ms a frame), less what stays a miss; not measured.
- **Counters added (always on, per thread, summed every 1,024).** "views of lists' tables per frame": found made for the recording, carried over from an earlier one (`VICTORY_VIEWS_PERSIST`), stale and made again, made new. It says how many of the views `ListViews::build` makes (16 % of the list samples, 12 ms a frame) a persistence would keep: `VIEWS_PERSIST` and `TABLES_FAST` were flat when the card was the wall (`tried.md`), and since `FOUND_KEEP` is on a copy made no longer moves `copies_mark`, which is half of the stamp that holds a kept view: the CPU is the wall now, so both are worth one run in the combined A/B.
- **Locks.** The mutex frames are 4.2 % self (lock) and 2.1 (unlock) of the list samples. Callers in the listed stacks: `Light::guard` in `HostList::scratch_at_with` 0.56, `resource::hosted_as` (the per-texture `Hosted.made` lock, taken by every list thread that names the texture) 0.25 and 0.31, `HostList::deferred` / `defer_refresh` 0.22 and 0.43, `defer_constants` 0.49, `HostHeap::keep_swap` 0.30: all `Light` locks (std mutexes in this mode) taken once per call, most of them of a list's own state and free of contention; cost, not waiting. `VICTORY_LIGHT_LOCKS=1` (exists, off, flat in the runs with the card as the wall, ag1/all1) makes them one compare-exchange and a plain store: for the CPU-wall run. No new lock code.
- **Not built, with the reason.** Skipping a view creation when the host slot already holds the same descriptor: the slot's content is also written by copies, and the compare costs a cold read of the slot (the cold memory is the cost); the persistence of views is the same idea at the right place (`ListViews`) and exists. Batching `CopyDescriptors`: already one call a run (`copy_runs`, `TABLE_LEAN`), and a run is no dearer than the calls it replaces (28 ns for 8). Redundant root and pipeline sets: `VICTORY_ROOT_DEDUPE` leaves out 27 % of 19,600 root argument calls a frame already, and a pipeline set is 14 to 47 ns. Cached root signatures: a root signature set is 5 ns whether or not it repeats; the layer sets one when it changes.
- **Gates.** `cargo build --locked --profile quick -p victory --features ab`; `cargo clippy -p victory-gpu --all-targets [--features ab] --locked -- -D warnings`; `cargo test -p victory-gpu --lib raw_twins` (2 passed); `cargo xtask policy`. Not run in the title: `TWIN_COPY`, `FOUND_BIG`, the counters' lines.
- **Run plan.** `RUNPLAN.md` of the worktree (not committed).

## claude/refresh-bw: what the refresh copies cost per byte (3/12, microbench and census from logs, no game run)

- **Question.** The submit chain's "refreshes ahead of the steps" take 5.45 ms a frame (host line: copies 6.8 ms, 52.6 MB, summed over threads, run pm1-1203-1203-0326). Is the byte move cheap enough to gain from another routine, or are fewer bytes the lever?
- **Where each refreshed byte goes (read from the code and from the diagnostics runs cb-rec1203-1203-0245, co2-ab3-1202-2034, tf-cb1-1202-2006; per frame, thread time summed).** Every refresh ends in `Shadow::take_now` and `copy_mapped`, then `safecopy::copy`: one `rep movsb`, on whichever thread holds the run (the submitting thread and the kept helpers, 256 KiB parts above 1 MiB; `take_all`). Runs taken into host copies: windows (destination in card memory the CPU maps, write-combined through the bar) 5.4 to 7.9 MB in 0.68 to 0.99 ms; card copies no shader writes (cached PC memory) 1.9 to 2.1 MB in 0.30 to 0.36 ms; card copies shaders write (cached PC memory, their CPU side) 21.6 to 23.6 MB in 5.7 to 10.5 ms. In all 31 MB, 750 to 840 runs (41 KB a run), 3.9 to 4.3 ms copying pages beside 4.5 to 6.1 ms asking the write watch and 10.7 ms in 733 refreshes (the other 4,400 of 5,100 spans a frame are known to copy nothing). copystat "moves" (time inside `read`, which is the byte copy): 5.06 ms for 37 MB (title copies included), 7 GB/s a thread.
- **Microbench, this PC (9800X3D, DDR5-6000), source 1 GiB scattered, pieces 4 KiB to 1 MiB, 1 to 8 threads, under the card lock** (`<data dir>/rea/claude-refresh-bw-findings.md` has the tables). Writes into write-combined memory top out at 27 to 28 GB/s whatever the routine or thread count (one thread reaches 25 to 27 from 16 KiB pieces); cached memory takes 20 to 40 GB/s a thread from a cold source and 50 to 100 GB/s on four to eight threads. Non-temporal stores (vmovntdq) lose in cached memory (18 to 28 GB/s, the ceiling of DRAM) and tie in write-combined. Prefetching 512 to 1,024 bytes ahead: +0 to +10 %. 32-byte loads and stores against `rep movsb`: cached memory -4 to +11 % (noise: three repeats disagree on the sign), write-combined memory +15 to +49 % on one thread for pieces of 16 to 256 KiB (28 to 40 and 41 to 53 GB/s), +1 to +5 % on four threads. With the source freshly written by other cores the two routines tie.
- **Verdict on the routine.** The byte move is not the cost: live it runs at 2 to 8 GB/s a thread, 5 to 10 times under what any routine does here, so about 8 us of every 41 KB run is not the copy. A faster routine can take at most the 0.7 to 1.0 ms a frame (thread time) of windows into the bar, a third of it: under 0.3 ms of submit wall. Not a lever. Built as `VICTORY_COPY_AVX=1` (off) so a live A/B can say if the lab and the title agree; a diagnostics line says which size class runs at what rate.
- **Fewer bytes.** The watch's unit is 64 KiB blocks (`watch::PAGE`); a block the title wrote anywhere is copied from the first to the last stale page of its run, cut at the range's ends (41 KB a run, so most ranges are small already). Pages of a copy whose bytes did not change are copied and, for card copies, sent up (29.6 MB a frame over the copy queue). Not cut here: skipping a page whose title bytes equal the CPU's side is unsound for a card copy (a shader may have written the card's side through a view nobody declared, and the title's rewrite of the same value has to win, as on the console; `SEND_CHANGED`, off since tile1-0) and cannot be read at all for the windows (a CPU read through the bar is 0.1 GB/s). The fraction of equal bytes was never counted: `refresh_split`'s probes sample 1 to 2 pages a frame.
- **Not found.** Pages copied twice in one submission (refresh, fills, stale pass): the `copied` ledger per 64 KiB page stops the second; fills are 8,100 a frame but 1 MB. Copies no list reads: `drop_known`, the memo and the list summaries leave out 4,400 of 5,100 spans already.
- **Next measurement (one live run).** `VICTORY_AB=2,VICTORY_COPY_AVX` on a `quick-diag --features diagnostics` build: the new line "moves of title memory per frame (VICTORY_COPY_AVX off|on)" gives calls, MB, ms and GB/s a thread by size class on both sides of one run. If the live rate is still 2 to 8 GB/s with the wide routine, the cost is in the run (faults, lock, cache misses of a source the title wrote on another core, TLB) and the next probe is a counter of page faults and cycles around `read_plain`, not another routine.
- **Gates.** `cargo build --locked --profile quick -p victory --features ab`, `--profile quick-diag --features diagnostics`, `clippy -p victory-gpu --all-targets -D warnings` (default features and diagnostics), `cargo test -p victory-gpu --lib safecopy` (9 passed, 1 ignored measurement; the new test covers every length 128 to 20,000 and 7 alignments of both sides, overlap, missing pages at either side and 2,000 faults on 4 threads), `cargo xtask policy`. Not run in the title.

## claude/chain-redesign: the submit chain's ceilings, and VICTORY_ASK_LINE (3/12, compiled, gated, microbenched; no game run)

Question: the submit chain is some 17.8 ms of one thread a frame (ring1-1203-1203-0412: head 1.83, asking the write watch 2.82, stale pass 0.86, refreshes 5.40, steps and fills 3.82, snapshots 0.11, send 3.00; 9.8 groups from 60 submissions, 64.7 fork-joins in which the lane works 6.7 ms and waits 3.6 to 4.1). Which part can come out, and what is each idea's ceiling? Read from the code and the logs of that run and of us1-1203-1203-0229 (stacks of the lane); the microbench is new.

**Where the asking's cost is (code, `watch::tight`; stacks).** `GetWriteWatch` with its reset is 3 to 4 us for each 2 MiB page table in which it finds a written page (a flush on every core the process runs on), 0.4 us a call and 2 to 4 ns a page walked. `NtGetWriteWatch` is 13.9 % of the lane's samples (us1). The cost goes with the number of askings that meet a write in a table, not with the bytes: 9.8 groups a frame ask the same big copies again, each flushing the tables it finds written.

**Verdicts, each with its ceiling.**
- *A cheaper detector for the big regions.* (a) Skip regions the title did not write lately, guarding them by hand: the walk of pages with no writes is 0.59 of the 0.9 ms of the bench for 873 MB (3/12, submit-chain), so at most 0.5 ms, bought with first-write faults on the title's threads (11 us each; R2 alone has some 110 faults a frame already). Rejected. (b) Always copy regions rewritten every frame, no asking: the watch finds some 1,561 pages (6 MB) a frame while 31 MB are copied already (64 KiB blocks, guarded memory), so a blind copy only grows the bytes (copying is 3.9 of the refresh's 5.4 ms). Rejected. (c) The title's own cursors (R2 chunk ring): `NATIVE_RING` oracle covers 99.1 % of R2's writes, frame gain 0 while the card was the wall; R2's share of the refresh and of the asking is not counted per region (no counter exists), so no ceiling can be given. Not repeated; the first thing a new try needs is that counter. (d) One walk a frame on a helper: the kernel takes askings one at a time (microbench, submit-chain: 1 thread 0.91 ms, 6 threads 8.8) and a helper's reset flushes the same tables. Rejected.
- *Asking less often over the same ranges (built).* `GetWriteWatch` calls are the cost, so fewer askings. A group may be answered from an asking made earlier if every list of it was in the line before that asking began: the title wrote what a list reads before it submitted it, and rule 2 keeps it from those bytes after. The lane's line is 13.8 submissions deep when a submission is added, so the lists behind are there. Ceiling, by microbench (192 MiB heap write-watched, 6 spinning threads so that flushes reach cores, 170 pages written between submissions, 24 ranges a submission, 40 frames, card lock held): 9 submissions each asked alone 2.11 and 2.46 ms a frame (the live line is 2.8); 2 to an asking 1.19; 3 to an asking 0.91; 4 to an asking 0.96. So 1.1 to 1.4 ms of the lane a frame if the line holds 2 to 3 groups translated; fewer when lists behind are not translated yet (the join stats count 11.4 refusals a frame for it).
- *Steps, fills and send (6.8 ms).* Per group: head 0.19, asking 0.29, refresh 0.55, steps and fills 0.39, send 0.31 (a frame's section divided by 9.8). Nothing in them is a per-frame constant: every constant is new each frame. 11.9 k fills a frame (one per draw's constants, 85 bytes on average, 1 MB; one thread, `copy_mapped`) cost 1.4 to 1.7 ms with the wakes of the helpers (`fill_now` 7.5 % of the samples, a third of it `NtAlertThreadByThreadIdEx`). They are read at the submission because the title may write them until then. A read at the list's close checked at the submission by the journal (as the descriptors are) could take that off the lane; it needs the guarded R2 pages' bits answering "nothing since", which is a second asking's worth of design: not built, ceiling at most the fills' 1.7 ms. The send's 3.0 ms are the take out of CPU sides on the send thread (1.67), the sync list (0.58) and bookkeeping; the take is one memcpy of 30 MB a frame, 20 to 40 GB/s in the lab, so not the routine (refresh-bw).
- *Fewer submissions (JOIN_PARTS, JOIN_MORE).* 60 a frame, 54.2 prepared with the one before, 9.8 groups. The stops, counted per attempt: a memory value not met 101.5, the next not translated yet 11.4, nothing behind yet 3.0, the most parts 2.2. A value wait stops a group because its writer is behind it in the line, on another queue: it cannot be joined without reordering the line, and `JOIN_MORE` lost in the A/B (+0.45 and +0.80, es5, nv6). The fixed cost a group carries is some 0.4 ms (head, asking, send bookkeeping), so 2 fewer groups would be 0.8 ms; the carried asking takes the asking's part of it without joining.
- *Overlapping groups on a second lane.* Already modelled (3/12): 17.8 to 15.5 ms with 2 workers if groups on another queue are admitted (4.6 of 9.8), not built; every prerequisite is in findings 3/12 (virtual declares, flight-aware plan, send-ordered flight, dispatcher).
- *Total.* No single idea takes the chain to 8 ms. The sum of what is measured and buildable: the carried asking 1.1 to 1.4, the fills at the close up to 1.7, a second lane 2.3. About 5 ms of 17.8, and then the lane is near 13 ms. The list threads' CPU (the other half of the goal) is not touched by anything here: the driver frames of the list threads are cold memory (cpu1-1203, retest of six switches), not call counts.

**Built: `VICTORY_ASK_LINE=1`** (off, `toggled_off!`, live with `VICTORY_AB=2,VICTORY_ASK_LINE`; `VICTORY_ASK_LINE_LISTS` 32, `VICTORY_ASK_LINE_MS` 8; code in `host/ask_line.rs`, `watch/standing.rs::carry_ask / carry_use / carry_end / carry_told`, `queue/behind.rs::with_line_lists`). A submission whose lists the standing asking does not hold ends it and asks the kernel anew, about its own ranges and the ranges of up to 32 translated lists behind it in the line (looked at under the line's lock before the kernel is asked, so each was submitted before the asking begins), and that asking stands as a `Standing` of the journal under a number of its own. The next submission, if every one of its lists (by the address of its summary, which the carry keeps alive) is in that set, sets the journal's one asking from the standing one and asks nothing. It ends at a list not held, at 8 ms, after a step of ours that may write title memory, at a settle for stale bytes, and when title memory is mapped or unmapped. What a told landing, a file read's notice or a completed read writes while it stands is noted in the journal above the carried number (`carry_told`), as `wrote` does for our copies.
- *Why the picture holds (rules).* Rule 1: a covered list was submitted before the asking, so every write it needs is behind the asking or still in the title's memory when its refresh reads (the refresh reads after the asking); a list put in the line later is not covered and asks. A write after the asking to a page of a covered range is for other data of the page; no bit is reset by anything after the one asking, so the next asking finds it. Rule 2: nothing changes when the title is told a list has run. Rule 3: a copy taken on the answers is stamped with the asking's number, which is older than the bytes (never newer), so a page noted after the asking is taken again: a byte the title wrote late moves twice, the others once. Test: `watch::tests::a_carried_asking_leaves_no_write_unnoticed` (a write before, a told landing after, a write of the title after; the second submission asks the kernel nothing and the late write is found above the carried number by the next asking). The other 63 watch tests pass.
- *What would show it wrong.* Meshes, hair or plants gone for a frame (absent.py count above the base's), constants that flicker; in the log, `E-GPU-*` copy-back warnings rising, the `REFRESH_CHECK` violations line (`VICTORY_REFRESH_CHECK=1` on a diagnostics build) above 0.
- *Not known.* How many submissions the line covers live (the new line says); whether other threads' askings inside the standing ranges, answered from the journal for up to 8 ms, change anything (they are hints that the submission verifies; the list threads' early refreshes and the textures' looks). Gain: not measured in the game.
- Gates: `cargo build --locked --profile quick -p victory --features ab`, `cargo clippy -p victory-gpu --all-targets --locked -- -D warnings`, `cargo test -p victory-gpu --lib watch::` (64 passed, 3 ignored), `cargo xtask policy`.
- Stats line (every build, per frame): "the standing asking of the write watch (VICTORY_ASK_LINE) per frame: submissions asked for, answered by it, fresh askings, lists of the line held, ended at a list not held / by age / by a step or a settle / at a mapping; with no summary".
- **Run al1-1203-1203-0438 (ASK_LINE=1): worse, parked.** 9.4 submissions asked for, 0.2 answered, 9.3 fresh askings holding 68.0 lists behind their own, 8.2 a frame ended at a list not held; asking section 2.82 -> 3.76 ms, screen p95 25.1 -> 27.2. The assumption failed: the next submission's lists are not yet in the line, translated, when the asking runs (the 68 lists asked for are mostly not the next group's), so the carried asking only widened each asking.
- **VICTORY_FILLS_AT_CLOSE (compiled, gated, not run; `host/fills_early.rs`).** Fills made at the close, asking the write watch about the source run before the bytes are read (stamp) and again at the submission; a run with a note above the stamp is made afresh. Left out: lists with a copy, a placed copy or a step of ours; overlapping destinations. Does not depend on the line. Microbench (card lock, 30 frames, hot cache): fills on the lane now 0.09 ms a frame; early 0.51 ms at the close on the list threads, 0.23 ms checking on the lane, 0.04 ms redoing the 10 % written late. It loses hot; the live cost of `fill_now` (1.4 to 1.7 ms) is then cold lines from the title's cores and the wakes, and a close-time read pays the lines on another thread and adds an asking a run, as `WARM_AT_CLOSE` did. Stopped here: no run proposed. Test `a_fill_made_early_stands_only_while_its_source_is_unwritten`.


## claude/mem-census: the memory census by class, and the submit chain by region (3/12, compiled, gated, not run in the game)

Question (front A of the memory overhaul): which region and which class of title memory costs how much of the submit chain (17.8 ms a frame, one thread), how many bytes move per frame, and who reads what on the CPU. Marks: [seen] in a log of this tree, [code] read in the code, [inf] inferred, [shares] a share of a diagnostics run applied to the release run's sections (the diagnostics run is 2/12 nm-origin9, 46 ms frames, thread ms inflated about 2.4 times; the release sections are ring1-1203-1203-0412: asking 2.82, refreshes 5.40, steps and fills 3.82, send 3.00 ms, together 15.04 of the 17.84; head 1.83, stale pass 0.86 and snapshots 0.11 have no region: they are the plan, the flights and the lane's own work).

**Built: `VICTORY_MEM_CENSUS=1`** (off, read once in `origin::classes`; a diagnostics build only, as the origin tags are; `--profile quick-diag --features diagnostics`). It keeps the origin tags on (so it also needs no `VICTORY_ORIGIN_CENSUS`; with only that one the old lines print as before) and adds, in the periodic stats line group, "memory census by class": five classes plus "no region", each with live regions and MB; write-watch asks (count, MB asked, MB found written, ms); span refreshes (empty ones, ms) and copies inside them; fills; other reads of ours; protect, unguard, write faults (count, ms); MB sent, compared, fetched, landed; card readers (ranges shaders were bound to, of them unordered access; indirect-argument uses; declared shader writes; copy destinations). Below each class: its four heaviest regions, and the six call sites of the layer's CPU reads (`file:line`, calls, MB, ms, us a call) that read memory of that class (new: `copy_mapped`, `read_into` and `read_there` are `track_caller` in a diagnostics build). The classes: 0 descriptor heaps the title keeps in its own memory (placed; registered in `create_heap`, dropped with the heap), 1 the rest of R2's chunk area, 2 regions the card wrote into (a fetch or a landing seen), 3 regions only the CPU wrote and the card read (a send seen), 4 regions the watch asked about and nothing was copied from or sent. Classes 2 to 4 are by what was seen, not by what the title does: a region moves to class 2 at its first fetch. Asks and compares count under the first address of the range asked (a 182 MB ask counts where it starts); refreshes, fills, reads, guards, sends, fetches and landings are exact. The title's own CPU reads cannot be counted (the guards are write guards): they stay a static proof. Nothing here moves a byte or changes an order; without the switch the diagnostics build adds one atomic load a call.

**The table (per frame, street save). Bytes are exact [seen nm-origin9]; "chain ms" is the region's share of the release section [shares]; a thread ms of diagnostics is not a frame ms.**

| region (class) | live | asked / found | refresh | fills + steps reads | sent | fetched / landed | chain ms: ask / refresh / fills / send = total |
|---|---|---|---|---|---|---|---|
| R2 chunk area (descriptor records, constants, nodes) | 28 MB | 8 asks, 780 MB | 6.4 spans (4.7 empty), 1.5 MB in copies | 9,390 reads, 12.8 MB (9,232 fills of 4.1 MB) | 10.2 MB | 0 / 0 | 0.93 / 2.27 / 2.36 / 1.24 = 6.80 |
| R3 (CPU ring and card output) | 49 MB | 16 asks, 411 MB | none | 2,506 reads, 1.0 MB (2,502 fills) | 0.40 MB | 1.10 / 0.06 MB | 0.08 / 0 / 0.48 / 0.05 = 0.61 |
| R4 (indirect arguments by the title, skinning output) | 105 MB | 16 asks, 288 MB | none (11 copies, 0.7 MB) | 187 reads, 4.1 MB | 4.7 MB | 1.36 / 0.09 MB | 0.05 / 0 / 0.46 / 0.57 = 1.08 |
| R0, R1 (never read) | 10.5, 1 MB | 16 asks, 642 MB | none | none | 0 | 0 / 0 | 0.54 / 0 / 0 / 0 = 0.54 |
| 1.3 GB pool | 1.3 GB | 680 asks, 168 MB | 605 spans (197 empty), 5.8 MB | 538 reads, 2.6 MB (533 fills) | 2.9 MB | 2.54 / 0.18 MB | 0.27 / 1.33 / 0.17 / 0.35 = 2.12 |
| 16 GiB reservation (CPU-only) | 16 GiB | 725 asks, 564 MB | 52 spans (none empty), 3.9 MB | 75 reads, 1.2 MB | 0.01 MB | 0 / 0 | 0.86 / 1.25 / 0.13 / 0 = 2.24 |
| page pool (26,118 one-page maps) | 1.7 GB | 40 asks, 287 MB | 33 spans (12 empty), 4.5 MB | 31 reads, 2.1 MB | 6.5 MB | 11.1 / 3.9 MB | 0.07 / 0.43 / 0.21 / 0.79 = 1.50 |
| others | | | | | | | 0.15 |
| sum of the four sections | | | | | | | 15.04 |

Beside the chain, on the title's threads [seen nm-origin9, diagnostics]: 339 write faults a frame (R2 120, R4 163, a 1.7 GB map site 33, R1 11, R0 6, R3 5) at about 13 us each, 4.4 ms of title-thread time; protect and unguard 2.8 ms of layer thread time (R2 1.54, R4 0.46, the 1.7 GB site 0.55).

**What the table says.**
- R2 is the biggest single row, 6.8 of 15.0 ms, and only 2.4 of it is fills: a native R2 (CPU-visible card memory) removes asking, refresh and send (4.4 ms) at no condition but the reader proof below, and the fills (2.4 ms) only if they become copies on the card (`card_fill`, in `native_r2` stage B, not run live).
- R2 + R3 + R4 together are 8.5 ms [shares]. The rest, 6.5 ms, is in regions the native model of R2 to R4 does not touch: the 16 GiB reservation (2.24 ms for 0.01 MB sent and nothing fetched), the 1.3 GB pool (2.12), the page pool (1.50), R0 (0.54).
- Two rows ask and refresh for nothing the card ever got changed in this scene: the 16 GiB reservation (asks 0.86 + refresh 1.25 ms [shares], compare found no changed piece: fetched 0) and R0 (asks 0.54, no copy, no send). They need no native memory: only a proof that nothing writes them (the card side: `declared` says shaders may write 250 MB of the reservation a frame, so the proof is a static one, or the new "found written" count staying zero over more scenes). Ceiling 2.6 ms of the chain, hazard: a missed write there is a vanished or stale object. Not built.
- The table has one number the older census lacked: who reads. The reads of ours in R2 are 9.4 k calls of 1.4 KB; any CPU read of card memory costs 0.5 to 1.6 us a scalar load (probe, `native_r2.rs`), so R2 in card memory with fills read by the CPU would cost 5 to 15 ms: the fills must stay off the CPU (`card_fill`) and the descriptor-heap reads (class 0 in the new census, whose call sites the new line names) must stay in cached memory, which is what held the parked run to 0.5 to 2.5 fps.
- R3 and R4 are written by the CPU (the title's rings, 4.7 MB sent) and by the card (fetched 2.5 MB, landed 0.15 MB a frame). The 0.15 MB landed is what a native placement must prove nobody reads on the CPU: at 0.015 GB/s a read of it is 10 ms worst case. Ceiling of a native R3 + R4 with the proof: 1.7 ms of the chain and about 170 of the 339 faults a frame.

**Per class: what the native model removes, its ceiling, its hazard.**

| class | removes | ceiling (chain ms) | CPU reader and rate | verdict |
|---|---|---|---|---|
| R2 outside descriptor heaps (constants, nodes) | asks, guards, 120 faults, refresh, send, compare; fills if card side | 4.4 + 2.4 | ours: 9.2 k fills a frame [seen]; title: 24 B nodes about 100 pops a frame (0.2 to 0.5 ms, title thread) [inf, static] | first; fills card side |
| R2 descriptor heaps (placed) | the same, if kept where the layer reads | the heaps' share of the 6.8 (size unknown until the new line runs) | ours: the heap-sync reads, 100 to 150 MB a frame of uncached reads at fl2 [seen, d083a1f4's tally] | cached memory, not card memory |
| R3, R4 (rings, card output) | asks, guards, 168 faults, send 4.9 MB, fills | 1.7 | landed 0.15 MB a frame: reader unproven | after the reader proof |
| R0, R1 | asks | 0.54 | none | stop asking (no native model) |
| 16 GiB reservation, 1.3 GB pool | nothing of the native R2 to R4 | 2.24 + 2.12 | unseen: the new line names the call sites | narrow by proof (see above) |
| page pool (textures, streamed data) | nothing | 1.50 | landed 3.9 MB a frame: the title does read it | stays |

**Counters that did not exist and now do (this branch):** reads of ours by class and call site (calls, MB, ms), bytes shaders are bound to by class (and as unordered access), the heaps of descriptors in the title's memory by size, class totals of asks with the bytes found written, and fault time by class. **Not counted, and why:** the title's own CPU reads (no read guards: static proof only); the stale pass and the head of the chain (no region); the send's bytes by the time of the send thread (bytes only). **Gates:** `cargo clippy -p victory-gpu --all-targets --locked -- -D warnings` default, `ab` and `diagnostics` features; build `--profile quick-diag -p victory --features diagnostics`; `host::tests`; `cargo xtask policy`. **What would show it wrong:** a class line whose members do not add up to the origin lines of the same run (use `VICTORY_ORIGIN_CENSUS=1` beside it), a class-2 region that moved there late (sticky flag), or the sum of class refresh ms far from the release section after the 2.4 scaling.
## claude/watch-dead: refreshes and askings by the pieces the lists read (3/12, compiled, gated, not run in the game)

Question: the submit chain asks the write watch about, and refreshes, ranges nothing sends (the 16 GiB reserve: 775 askings a frame, 585 MB asked, 3.3 MB found written, 59 refresh spans, 3.6 MB copied, sent 0.00 MB, fetched 0; memcen3-1203-0631, diagnostics, ms about 1.6 to 2.4 times the release's). Marks: [seen] in a log, [code] read in the code, [inf] inferred.

- [code] The asking is not by what a list declares but by the span of a copy: `Batch::copy_spans` keeps, per copy, one range from the lowest to the highest address any list of the submission refreshes (`front_spans`, `join_keys` do the same for the front refresh), and `ask_once` asks about those spans. The refreshes of the copy then look up and take every page of the span the title wrote. A list that reads a few places far apart in a big copy thus makes the whole stretch between them an asking and a refresh.
- [seen] nm-origin9, `once_line`: 8.7 submissions, 272 kernel askings over 898 MB walked for 861 MB of ranges given (VICTORY_ASK_TIGHT_KB=512). So the walk of the gaps between spans is already small (4 %); what is large is the span itself, 99 MB a submission.
- [seen] The "R0 asks 642 MB" row of the census is an artifact: asks are counted under the first address of the range asked, and the asks that begin in R0 (10.5 MB) average 40 MB: they are the joined askings that go on into R2 to R4. R0 and R1 are guarded (6 and 11 write faults a frame) and their questions are answered by the bits. Nothing to skip there. Release run ring1-1203-1203-0412 already leaves 343 kernel askings a frame out for view memory (guards, VICTORY_PORT_GUARD=1), so the class 3 questions are largely not kernel askings in the release.
- [inf] What is dead in class 3: a hole of a span is written by the title (streaming, other copies' windows) but read by no list of this submission; its pages are noted, copied into the copy and cleared for nobody (3.6 MB copied, 0.00 MB sent). Not proved: how much of the 3.6 MB lies in holes; the counters below give it.

**Built: `VICTORY_WATCH_LAZY=1`** (off by default, `toggled_off!`, live with `VICTORY_AB=2,VICTORY_WATCH_LAZY`; `host/watch_lazy.rs`, `host/refresh.rs`). `copy_spans` also keeps, per copy, the ranges of each list (the list summaries' spans, or the steps' ranges); joined when under 512 KiB apart; a copy whose span holds 1 MiB or more of holes and at most 256 pieces is split. Then (a) `gather_ranges` gives the one asking the pieces, not the span; (b) `execute_refresh_batch` (front and flush) refreshes a span piece by piece (`refresh_one`), the span whole if either end lies in no piece; (c) `Batch::add` adds to the pieces any range they do not hold and takes the copy out of `ahead` (so a front refresh by pieces is never taken for a refresh of that range). Not done (as before, by span) with `VICTORY_MARKS`, the early refreshes (`FRONT_AHEAD`, `FRONT_JOINT`) or `VICTORY_ASK_LINE`: their stamps claim a copy's span "taken". The launcher has VICTORY_MARKS=0.
- Rule 1: the pieces hold every range a list of the submission refreshes, so what a list may read is asked and refreshed as before; what no list of the submission reads is left. Rule 3: a hole is not asked, so its kernel bits are not cleared and the journal has no note of it as taken; the first later submission that reads it asks once and finds every write since (the same mechanism that leaves a range out around a shader's writes in `Shadow::update`); a byte moves once, at the first read. Rule 2: no change.
- Fails safe: a range the pieces lack is asked by the kernel on its own and refreshed whole (`writes` falls back when the journal does not hold it); the pre-filters (`told_known`, `nothing_new_in`) work on the span and say "not clean" over a hole, so a copy with a stale hole is looked at each submission, by pieces.
- Stats line (every build): "refreshes by pieces, per frame (VICTORY_WATCH_LAZY)": submissions split, copies split, MB of their spans, MB asked and refreshed, MB of holes left out, pieces refreshed and MB copied, spans taken whole, ranges added late, and the pieces that met a hole of the copy's last split and copied something (MB: an upper bound of what a hole held that was written and is read now, i.e. the cost moved to its first reader).
- Test: `host::watch_lazy::tests` (pieces, whole-span fallback, late range). Gates: clippy -D warnings (default, ab, diagnostics), `host::refresh` tests, build quick ab, policy.
- Not run. Not known: the share of the spans that are holes (the line gives it), and whether leaving holes un-asked makes the first reader's ask dearer (a hole written for several frames is one asking over a larger run of written pages; the kernel's cost is a flush per 2 MiB table found written, so the same tables are flushed once, later).
## claude/heap-watch: the descriptor heap class (class 0) in the submit chain (3/12, compiled, gated, not run in the game)

Question: class 0 (the placed descriptor heaps, R0+R1+R2, 39.8 MB; memcen3-1203-0631, diagnostics, thread ms inflated 1.6 to 2.4 times) asks the write watch 34.7 times a frame for 3,031 MB, 12.7 of 14.6 refresh spans are empty, 7,642 small reads at the fill site, heap sync 14.9 ms over 146,591 slots for 261 changed pages. What of it is on the submitting thread, and what can go.

**Read in the code [code] and the log [seen memcen3]:**
- The heap sync (`descriptor.rs::sync_heaps`) runs on its own thread ("victory-heap-sync", `sync_aside`); the submission waited 0.00 ms for it (the line "heaps' records: the lane waited 0.00 ms", ring1-1203-1203-0412). So its asks (1.68 ms of the 14.92 diagnostics ms) and reads (11.55) are not on the lane's chain: they are CPU and memory traffic of the pool threads it shares (the landing pool, `land::each_view`). The 16 asks a frame of 40 MB that the census files under "R0, R1: never read" are this thread's whole-heap `Tracked::take`, one per round (10.8 rounds asked at the title's submit plus the early rounds every 4 ms).
- The asks "R2: 8 a frame, 780 MB" average 97 MB, above R2's 28 MB: they are the lane's unions (`ask_union`, runs joined up to `AHEAD_MAX`) filed by their first address; part of that time is R3 and R4. Not separable from this log.
- Class 0 is guarded view memory (131 write faults and 87 protects a frame, 1.7 ms of title-thread time; 148 of 261 pages guarded). A "no write since" verdict for it is the guards' bits, which `drop_known` and `nothing_new` already use; the 12.7 empty spans are spans a block left open (rest 3 ms) keeps telling as written at each asking. A memo of the last answer was measured and stopped (`VICTORY_REFRESH_MEMO`: the check on the submitting thread cost what the threads saved), and the epoch certificates of `dirty.rs` need all blocks of a span clean by their bits, which a heap written at 130 faults a frame is not for most of a frame. Not built.
- The "7,642 small reads" are `fill_job`'s `copy_mapped` (constants the title wrote into the ring, copied to scratch: 417 bytes on average, 1.2 us a call [seen]). They read the title's cache lines, cold on the core that made them; fewer asks do not change them (`FILL_MERGE`, `FILLS_AT_CLOSE`, `FILLS_BESIDE` are in tried.md). They go only with native memory (the fill on the card, `native_r2` stage B).
- The waste that is provable: in `sync_heaps` the default path copies the whole 64 KiB page (`read_into`, 16.9 MB a frame, 259 calls, descriptor.rs:688 in the census) and then compares only `changed_slots` of it: 146,591 slots, 4.7 MB at 32 bytes. About 70 % of the bytes copied are never looked at (the slots past the host heap's cap, 1,000,000 slots, are the title's reserved table slots).

**Built (off): `VICTORY_HEAP_WATCH=1`** (`descriptor.rs::heap_watch`, `toggled_off`, A/B-able): the page's read is cut to `[first slot, first slot + count)`, the records the compare looks at; a page with none of them is not read. The same bytes are compared and mirrored; nothing is written; no state of the watch changes. Rules: 1 (the records are read again at the submission by `THIN_VERIFY`; this only reads fewer bytes of what it read), 2 (nothing of ours is owed to title memory here), 3 (a record read is the one compared with the last seen, as before). **`VICTORY_HEAP_WATCH_ASK=1`** (needs the first): the round asks the watch only to the end of the page that holds the last slot with a host counterpart, not the reserved tail. The hazard is that the tail's blocks, left open by faults, are re-guarded by the next asking that names them (a refresh on the lane) instead of by this thread: the census lines "guards protect / unguard" of class 0 and the lane's "asking" section tell. Counters: the line "heap watch ... per frame: MB of the changed pages not read, pages with no host slot not read, MB of the heaps not asked".

**Ceilings (diagnostics ms of thread time, divide by 1.6 to 2.4 for release):** `HEAP_WATCH`: the page copy was 7.4 of 12.7 ms of copy plus compare (heapsync-ab1, 35 MB), 70 % of it unread bytes: about 5 ms of pool-thread time, 12 MB a frame less memory traffic; on the chain: 0 (the lane did not wait). With `SYNC_IN_PLACE=1` the page buffer goes as well (the player build sets it; the development launcher does not): a run that A/Bs both says which. `HEAP_WATCH_ASK`: up to the asks of the tail, 1.68 ms of the 14.9 at most (0.7 release), off the chain, with the hazard above. **Not a cut of the 17.8 ms chain; the chain's class 0 share is fills (2.4 ms release) and the spans of R2 (2.3), which the native model removes, not the watch.**

**Gates:** build `--profile quick -p victory --features ab`, `cargo clippy -p victory-gpu --all-targets --locked -- -D warnings`, `cargo xtask policy`, `cargo test -p victory-gpu --locked descriptor` (no test names it). Not run in the game.
## The 174 MB heap's refreshes: what "copied from 0x13380000+0xae00000" counts, and `VICTORY_ASK_PRUNE` (3/12, claude/copy-174; compiled, gated, not run in the game)

What the copystat line is. It is not a copy and not the card: `copystat::range` is called from `Batch::update` (`host/refresh.rs`) for every refresh of a host copy, with the length of the refreshed span (not the bytes copied) and the time of `Shadow::update`. `memory 0x40000` is `MEM_MAPPED` (the title's section mapping). The span is the title's one buffer over R2..R4 (182,452,224 bytes; in capture-2 resource 465, "title buffer 0x2320000+0xae00000", its card side 603). So "14.3x/frame, 2613 MB/frame" is 14.3 whole-buffer refreshes (one per submission that reads it, plus the refresh `flush_one` does before a step that writes a range of it), and "4.79 ms/frame" is CPU thread time (diagnostics, inflated 1.6 to 2.4x) of those 14.3 calls. memcen3-1203-0631 (class 0 by first address): 14.6 spans, 12.7 empty, 4.82 ms; 26.5 copies and 1.7 MB, 0.29 ms. So 94 % of the time is finding that nothing is to be copied, not copying. The bytes that go to the card are the changed ones only (rule 3 holds already: 1.7 MB a frame from this buffer); the 12.8 MB a frame the replay prices at 1.08 ms of card are the sends, which this change leaves as they are.

Ceiling. Card: 0 (nothing the card runs changes; capture-2 replay with the switch on and off: 15.81 and 15.77 ms busy, picture blake3 218f02ad8118fab4 both, equal to the recorded one; the replay has no title memory and never reaches this code). CPU: at most the 4.5 ms (diagnostics) of the empty spans; the part this switch takes is the journal's walk.

Where the time goes (read in code, matched to the numbers). A refresh asks `watch::writes` for the whole span. The answer carries a note for every 64 KiB page of the span that was ever noted (up to 2,800 for 182 MB, the card-written R3 and R4 included), built from a BTreeMap walk under three held parts, then `copy_stale` walks every page. 114 us an ask in the log (34.7 asks a frame, 3.97 ms). The kernel's share is small (all threads, all copies: 324 askings, 1.2 ms; noting in the journal 2.2 to 2.7 ms and guards 1.8 to 2.3 ms of 8.5 ms in 1,500 askings).

`VICTORY_ASK_PRUNE=1` (off, read once, live with `VICTORY_AB=2,VICTORY_ASK_PRUNE`): `Shadow::update_skipping` computes the floor, the lowest asking after which any page it will look at (the range outside `skip`) was taken, and `watch::writes_above` returns only the notes above it (`Notes::range_above`; a part, and a 4 MiB group of pages, whose highest note is at or below the floor is not walked: `max_written` and `RECENT_GROUPS` are raised by every note under the part's lock and never lowered). A note at or below the floor is of a write every such page was taken after, so `copy_stale` decides the same without it; the notes are made as before and the kernel and guards are asked as before. `copy_stale` checks the floor again under the lock of `copied` (a page's stamp can be lowered by a copy that stamps its own, older asking): if any page is below it nothing is done and the refresh is redone with the journal's whole notes (`watch::noted`; counted as "floors given up"). With the switch unset the floor is 0 and `range_above` is `range`: the code path is the old one.

Measured without the game: microbench (quick profile, hot, 2,800 noted pages, 10 above the floor) the walk 19.5 us whole, 1.2 us pruned; `parts_pieces_and_ranges_agree` now also checks `range_above` against the filtered `range` for random floors, a part at a time and held. Expected on the heap: the walk is one part of the 114 us an ask (the guards' and the page loops remain, and the floor costs two passes over the copy's stamps, about 3 us each hot), so the ceiling here is about 0.4 ms of thread time hot and some 1 ms with cold maps, not the 4.5. Not measured live. Stats line: "refreshes' askings per frame (VICTORY_ASK_PRUNE)": askings with a floor and their notes a call, whole askings and theirs (the A/B contrast), floors given up (should be near 0).

Not done, and why: a memo of the clean gaps around the card-written ranges (so the 12.7 empty spans would ask nothing) is the larger cut but needs the journal to be current for kernel-watched memory, which only guarded blocks give; it needs a live count of which of the asks find notes inside skip ranges first.
### Native R2: live run and verdict (3/12): parked

Run fl2-1203-1203-0058 (all switches stacked, `VICTORY_NATIVE_R2=1`): the heap was placed as designed (block placed, mapping at 0xf5200000, answers counted, no fall back), and the run held 0.5 to 2.5 fps. CPU reads of the heap: 100 to 150 MB a frame in 64 KiB pieces, the card idle 200 to 600 ms a frame. Cause: the descriptor heaps the layer reads on the CPU to translate are in R2, and heap-sync reads the pages the write watch reports written; at the scalar speed of card memory (4 ms a page) that is seconds a frame. R2 in CPU-visible card memory is CPU reads by design. Verdict: parked, switch off, code kept (stage B, streaming reads, tally by call site). Not measured: what streaming loads would give in the title.


## Native R2 v2: the descriptor heap is all of R2, so a split by range cannot be built (3/12, claude/native-mem, probe only, no game run)

- **Where the layer learns the heaps.** `descriptor::create_heap` gets the placed view heap from the title: it spans R0, R1 and R2 (1,245,184 slots of 32 B = 39,845,888 bytes = 11 MiB of R0 and R1 plus the 216 chunks of 0x20000 of R2, exact). The tables of a draw are carved from the same per-thread bump allocator and chunks as the constants and the list nodes, so a chunk holds all three. No range of R2 is "the tables"; leaving the descriptor heaps out of the card memory leaves out R2.
- **Why the parked run read 56 MB a frame.** 864 calls of 64 KiB = R2 twice a round: the write watch cannot report writes to the card mapping, so heap-sync reads every page. A table record read in card memory costs 505 to 633 ns against 1.3 to 1.7 ns cached (probe below); about 60k slot reads and 2 MB of tables a frame make that tens of milliseconds. The tables must stay cached.
- **Probe `native_r2_split_two_holes`** (`tests/native_mem_probe.rs`, ignored, card lock held): two GPU_UPLOAD heaps in two holes of one span below 4 GiB with a gap of ordinary memory between them. Heap one of 32, 64 and 174 MiB and heap two of 154 MiB each map on their hole's start; the gap commits as cached PAGE_READWRITE afterwards. A heap of 24 MiB or less is not mapped in its hole (the driver sub-allocates it, mapping above 2 TiB), in either order. So the split is one heap that starts after a gap at the front of R2, not a small heap for R2 alone.
- **What it needs and is not built.** The table allocation is its own title function (two callers), so tables can be sent to a gap. The title's chunk allocator must not use the gap: its base and count come from three loads that cannot be displaced by the existing hook stub, and moving the base moves the card address the title forms from its two bases. Constants in card memory also need card-side fills (the stage B drain, FILLS_AT_CLOSE not run). Ceiling if all holds: 3.0 to 5.4 ms of the 17.8 ms of the submit thread (refreshes about 2.2, write watch about 0.8, fills 0 to 2.4) and 0.45 ms of card. Details with title addresses: `claude-native-mem-findings.md` in the title data folder.


### Native R2 level 2: the tables in a ring in PC memory, the constants' chunks on the card (3/12, claude/native-mem, built, not run)

`VICTORY_NATIVE_R2=2` (off, read at launch; `VICTORY_NATIVE_R2_GAP_MB`, 6 by default): the static check of the title (decompiler) found no reader of the title's two bases or of its chunk records that a gap needs moved, so nothing of the title's globals is patched.
- **What the check found.** The title's bases (R2's CPU base and GPU base, the chunk base, chunk size and count, the chunk records) are written once, by the block builder and the routine that builds the chunk records, and only read afterwards (11 and 13 readers, all in the allocator, the constant-buffer and indirect-argument code). The chunk pool is a list of 88-byte records in chunk order that the pool's scan walks from the front, skipping any record whose ticket says taken; a taken record is never handed out and never returned. So the front chunks of R2 can be kept from the title by marking their records taken once, right after the title builds them, and no base moves: card addresses, chunk indices and heap offsets stay as they were.
- **Built.** (1) The title's table allocation (its own function, two callers) is replaced by `victory_core::r2gap::tables`: tables come from a bump ring in the gap, the front of R2 (6 MB by default, 48 chunks, three frames of tables at 2 MB a frame) in four slabs, each written again only after the lists that could read it have run (see below); until the records are trimmed, or if their shape is not the expected one, it makes the call the title made. (2) A stub on the call that builds the chunk records marks the gap's records taken (`r2gap::trimmed`, checks area base, chunk size, count and each record's base). Both hooks are installed by the loader only with the switch at 2, a known build and the exact bytes (`hooks::r2_tables`; places in the title folder). (3) The card's heap starts after the gap (`native_r2`: the hole is the heap less the gap, the block's front reserves R0, R1 and the gap as PC memory, the title's calls over the gap are made for real, the split that ends where the heap begins is answered). (4) The title's heap resource, which begins at R2's first byte, is placed on a reserved buffer of gap plus heap whose first tiles map nothing (the card never reads tables), so offsets stay the title's; it is mapped to the heap on the host queue at the first submission. (5) The write watch is not asked about the card's part.
- **Card fills.** Not changed: main has the fills as copies in a prelude list, one barrier call a list (`6091ed2d`). The prelude variant of `2bff539e` (per chunk) conflicts in five files with main's version and was not taken.
- **Gates.** Build quick (ab) and release, clippy -D warnings for core, loader and gpu with all targets, `r2gap` ring test (inside the gap, aligned, wraps), policy. Not verified: everything in the title (hooks, the pool's scan skipping the taken records, the reserved buffer, the splits). The stats line "native r2:" gains the gap's counters.

Follow-up of `VICTORY_NATIVE_R2=2` (static, no run). (1) Bytes of the two hook places checked offline against the title image: the 15 bytes of the table entry match the expected ones, the displacement of its load of the descriptor size lands on the global the title folder names, the add of the context offset is the one named, the allocator call inside it reaches the allocator named, and the call that builds the chunk records reaches the init routine named. (2) Ring and lists: the ring is four slabs; a slab left at present F is written again only when two presents have passed and every submission counted at present F+2 has finished (a frame's lists are submitted before its present, the second present leaves a frame for other threads). If the next slab is not ready the call goes to the title's allocator (never waits: no title thread stalls) and `busy` counts it in the `native r2:` line. (3) Pool empty: when the chunk pool has no free chunk the title polls with a one-millisecond sleep on the recording thread until a fence frees one, a stall and not a deadlock. 216 chunks, about 100 popped a frame, 2 frames in flight: the pool is nearly full as it is. Tables are about 16 chunks a frame (2 MB); the gap takes 48 chunks out of the pool and takes about the same demand out of it (three frames of tables that lived in chunks), so the pool stays as full as before; 6 MB is the least that does that. A busy fallback adds demand: if `busy` is not near zero in the first run, raise `VICTORY_NATIVE_R2_GAP_MB` (each MB is 8 chunks) and read the standing time of the title's chunk wait.
Follow-up of `VICTORY_NATIVE_R2=2` (static, no run). (1) Bytes of the two hook places checked offline against the title image: the 15 bytes of the table entry match the expected ones, the displacement of its load of the descriptor size lands on the global the title folder names, the add of the context offset is the one named, the allocator call inside it reaches the allocator named, and the call that builds the chunk records reaches the init routine named. (2) Ring and lists: the ring is four slabs; a slab left at present F is written again only when three presents have passed and every submission the host had begun at present F+3 has finished (see the live run below for why the count of submissions in the line is not used). If the next slab is not ready the call goes to the title's allocator (never waits: no title thread stalls) and `busy` counts it in the `native r2:` line. (3) Pool empty: when the chunk pool has no free chunk the title polls with a one-millisecond sleep on the recording thread until a fence frees one, a stall and not a deadlock. 216 chunks, about 100 popped a frame, 2 frames in flight: the pool is nearly full as it is. Tables are about 16 chunks a frame (2 MB); the gap takes 48 chunks out of the pool and takes about the same demand out of it (three frames of tables that lived in chunks), so the pool stays as full as before; 6 MB is the least that does that. A busy fallback adds demand: if `busy` is not near zero in the first run, raise `VICTORY_NATIVE_R2_GAP_MB` (each MB is 8 chunks) and read the standing time of the title's chunk wait.

Live run nr1-1203-1203-0656 (release PGO, `VICTORY_NATIVE_R2=2`, 18 fps: the street save at the title's heavy part). Prep model sections fell (head 0.23 ms from 1.83, refreshes 2.25 from 5.40, steps 2.11 from 3.82, send 1.15 from 3.00); CPU reads of R2 26 calls and 0.19 MB a frame; hooks applied, 48 chunks kept, status 1. Two faults of ours, both seen in its log:
- The ring stopped being used at the 31st wrap (1,001,466 allocations in all), 0 allocations a frame after, and every call after went to the title's allocator (11.7 million). The slab test compared the finished count with the number of submissions begun plus the line's count of submissions not begun, a count that carries presents and joined parts and which a leak holds high for good; the finished count also could go back (a plain store by two landing paths). Now the test counts only submissions begun, three presents after the slab was left (the line returns a present only after the one before it was shown, so everything submitted before the slab was left has begun by then); the finished count only grows (`fetch_max`); the `native r2:` line says submissions begun, finished, in the line and presents, so the next run shows which one stood.
- `host/place.rs`: the card scratch of the list fills made 43 committed 1 MiB buffers a frame (66,634 MB made in the run, 0.9 a frame cut from blocks) because 88 lists a frame each take a chunk and only 16 chunks went back to the spare pool when the lists reset. The fills are 45 KB a list (3.9 MB a frame in all). Now a list's first chunk is 128 KiB and the later ones 1 MiB, with 384 and 32 kept spare. Not measured in a run. Card time of the title's lists was 16 ms (6.1 ms at 37.7 fps just before, 8.8 ms in the earlier base): the churn is the one thing of ours in that log that is new at that moment (43 committed buffers a frame made and made resident, with the texture first uploads 900 frames late), the cause is not proven; the next run's `unordered-access buffers per frame` line (made committed per frame, expected near 0) and the flight line say whether it is gone.

Live run nr2-1203-1203-0708 (fe010b7e, 31 fps, the six list threads the wall: 54 to 63 ms of 'translating a list's calls'). The ring was not stuck: it worked the whole run (21 million allocations, 733 wraps, 6,700 allocations and 1.57 MB a frame) and the 'stops for good' was one window of the line. What the line showed is 2.5 million calls (11 %) sent to the title's allocator because the next slab had not met its lists, so those tables were in card memory, where the layer's CPU reads each record at 0.5 to 1.6 microseconds, and a four-slab ring of 6 MB (3.8 frames) cannot hold three presents of lag plus the slab in use. Changed: 16 slabs of the gap; the gap 8 MB by default (64 chunks; the pool has 152 left: the title polls with a 1 ms sleep when it has none, so watch the stand of its chunk wait); a call that finds the next slab not ready waits (yield, at most 4 ms) before it goes to the title's allocator, and the line counts the calls that waited and those that gave up (the second must be 0). The layer's reads of descriptor records through a handle (`descriptor.rs`, `descriptor/host.rs`) are counted when they lie in the card's memory (`native_r2::seen`; the 'reads by the layer's CPU' tally only saw `read_into`): a count above 0 in the line is a table in card memory. Not run.

Run nr3-1203-1203-0720 (b7b0ae0f, 23.5 ms p50) and its ustack (list threads running 7,627 to 10,895 samples; `State::tables` self 13 % to 21 %). The `native r2:` line counted 3,904 descriptor-record reads a frame in card memory in the busy windows (782 in the next; the 0.17 quoted was an idle window): about half a read for each table allocation of the ring, while only 210 calls had given up. Those were not the 210. The title has a second table allocation, the compute context's (`0x14248ca60`, called by the compute flush `0x14248c6b0`; same 15 entry bytes as the first, same descriptor size global, its allocator `0x144e32440` with the offset `0x12300`), which the loader did not hook: its tables (the title's compute queue runs 4 to 10 ms of the card's frame) came from the title's chunks, that is from card memory, and the layer's CPU read them record by record. Both entries now go to the ring (`r2gap::tables2`; title folder keys `r2.tables2.*`, `r2.alloc2.rva`; the loader line says applied=3). The other readers of the descriptor-size global (`0x141a0e040`, `0x144e31bb0`, `0x144ecc830`, `0x144fd2b50`, `0x144fd2bf0`, `0x144fd2c60`) write or measure records, none allocates. Counted now in the line, for every pointer read of a record or of the table's words (the draw's translation, `State::tables`' key, the native translation, the submission's second look, descriptor handles): reads in card memory a frame, and how many of them in a table that gave up (a small list of the tables the title's allocator made for the calls that gave up). Calls that find no slab wait up to 16 ms (the wait is counted, in ms); the 4 ms of before gave up 210 times. The constants of State::tables (CBV contents) are not read by the CPU there: they are filled by card copies (`card_fill`), the CPU copy of title memory goes through `read_into`, counted by the line's first number (25 calls, 0.18 MB a frame in nr3). Not run.

Isolated pair (same exe, 60 s each; nb0 all off 19.12 / 25.63 ms, nn2 `VICTORY_NATIVE_R2=2` only 24.52 / 29.35 ms; prep chain 17.2 to 11.7 ms) and their ustack pair (usb0 base, usn2 native; percentages in the files are of the running samples of the class, not of all). What is the same or lower in native: every layer thread class ran less (list 9,654 to 8,667 running samples, submit 3,362 to 2,435, ours 791 to 499, title 725 to 567), the system CPU 86 % to 65 %, the list threads and the submit thread stood idle more (the submit thread 1,421 samples waiting for a job against 3): the layer is no longer the wall, it waits for the title. What is new in the native title class: one function of the title (code at RVA 0x32648b0 to 0x3264aa8, inside the big per-view routine that starts at 0x143261fd0, called from a thread of the title's job system) holds 22 % of the title's running samples (7 instructions, 4.6 + 4.6 + 3.9 + 3.2 + 3.0 + 1.4 + 1.4 %; 0 % in the base) and about 0.6 of a core of wall time (125 of the 203 samples a title thread gets). Each of those is the instruction after a load: of a bit-set word (`mov eax,[rax+rcx*4]; bt`) and of the fields of a 64-byte record through a pointer the loop advances by 64 (`vmovaps xmm0,[rbp+20h]`, `vshufps xmm0,xmm0,[rbp]`, `vmovss xmm1,[rbp+30h]`, `vinsertps xmm1,xmm1,[rbp+38h]`, a half float at +3Ch): the loop that goes through the view's records, 64 bytes each, for each of up to 255 items. A record that is read like that once per item per light is a scalar read of write-combined memory when the array is in the card's heap: 0.5 to 1.6 microseconds (the probe), so the title's own culling now waits on the PCIe bus where it hit its cache. This is the cost that moved: the chain is 5.5 ms lighter and the frame 5.4 ms heavier. Not known: which part of the heap the array is in (R2's constants, which the title writes in the same call for the card and then reads back, is the likely one; R3 and R4 are also in the card's heap). `VICTORY_R2_READ_SAMPLE=1` (off; level 2; costs a suspension of one title thread every 2 ms) looks at one title thread at a time and, when it stands inside those instructions (`r2.sample.from`/`to` in the title folder), counts where rbp points: the gap, the card's heap by 4 MiB from R2's first byte, or elsewhere; the `native r2:` line says it. Not run.

### Read sampler fixed; producer of the 64-byte record array

The first sampler (nn3: 44066 looks, 0 inside the loop) added the loop's offsets to the host executable's base, not to the
title's image base. It now uses the base the loader gave (`r2gap::image`) and compares the absolute Rip. Every look whose Rip is
anywhere in the title's image also checks rbp, rax, rcx, rdx, rsi and rdi against the card's heap: one row per register, 4 MiB
buckets from R2's first byte, plus the top 8 Rip offsets of such looks. One look per millisecond. Off unless VICTORY_R2_READ_SAMPLE=1.

Producer of the records (read in the decompiler, not run): the object that owns them holds the array in the field at +0x298 and
its count at +0x228. The array is allocated in the draw-list builder method of the object (class vtable slot 3), as
`count << 6` bytes with alignment 4, class 1, pool 1, by the title's pool allocator entry (a thin wrapper over the lock-free
bump allocator that takes size, alignment index and pool index). The pool bases are a ring of per-frame blocks, advanced once a
frame by a small function that copies the current block of each pool into a table of bases; the blocks are made once, at start,
by the pool setup function (size from its first argument shifted by 10). The bitsets at +0x2E0 and +0x2F0 come from the same
allocator. So the records are written by the title's own CPU in the builder, every frame, into a per-frame pool block. Which
region the blocks lie in is what the sampler's buckets tell; the fix is to place those pool blocks (one allocation at start)
in the gap or outside the card arena, as was done for the tables. Addresses are in the title folder notes.

### Card arena holds R2 only; R3 and R4 stay ordinary memory (VICTORY_NATIVE_R2=2)

Run nn4 (sampler fixed): of 1,293 looks with Rip in the title's image, the registers that held heap addresses pointed at 72-76,
92-96, 108-116 and 172-176 MiB from R2's first byte (R3 and R4), through the culling loop and a second site reading 172-176 MiB; none
at 24-40 MiB. The title's CPU reads there, and a scalar read of write-combined memory costs 0.5 to 1.6 microseconds.

Built, not run: with `r2.bytes` in the title folder (R2's size) the mapped heap is R2's chunk area less the gap, padded to the 32 MiB
a GPU upload heap needs to map in its hole (so R3's first bytes, up to 40 MiB from R2's first byte, are in it: the samples show no
read there, from 1,293 looks only). R3 and R4 after it are plain title memory: the block's reservation gets a second placeholder
for them after the mapping (`native_r2::block_tail`, kept reserved at launch like the margin), which the title splits and maps as
before (a split or map over the mapping's end is made for real for the part outside it). The title's heap buffer, which begins at
R2's first byte and reaches the end of R4, is no longer placed whole: its card side is the reserved buffer of gap, mapped heap and a
device-local heap for the tail (`native_r2::mixed_card`), and the write watch refreshes the tail into it as for any title buffer,
asking nothing about the mapped part. Card fills of constants out of the mapped heap work on that buffer as before
(`Shadow::arena_backed`). Without `r2.bytes` the old layout (all of R2 to R4 mapped) stays. All counters stay; the sampler
reports the whole of R2 to R4. Not verified: the title's splits and maps over the tail, the first refresh of the tail, the states
of the reserved buffer, anything in the game.

### The tail run stopped at 0.4 fps: the refresh asked the watch about the mapped heap (nn5, 3/12)

Run nn5 (c9e16060): the refresh copied a whole range (not write-watched) at 2.4 s a frame. Cause, read in the code: the heap's buffer
spans R2 to R4, and `Shadow::update_skipping` asked the write watch about its whole range, the card's mapped heap in the middle
of it included; the kernel and the guards cannot answer for a mapping of card memory, so the answer was "not watched", the
copy was marked not watched for good and took the 140 MB whole, reading the mapped part through the bus as well. The tail's
reservation was not at fault: it has the flags of the old block (a placeholder, `0x42000`; placeholders never carry
MEM_WRITE_WATCH, their views are guarded). The buffer did match (the log has the copy made at R2's first byte, 182452224 bytes):
"0 buffers placed" is right, since the heap's buffer is no longer in place, and the card fills and the ring waited behind the stall.
Fixed: `update_skipping` and `copy` refresh only the parts of a range outside the mapped heap (`native_r2::outside`);
the first time a copy of the heap's buffer is found not watched an error says so once with the range (E-GPU-NATIVE-R2-TAIL-NOT-WATCHED).
Test: the layout (mapped bytes, tail) and the parts outside the mapping. Not run in the game.

### nn6 crash at load: a landing wrote the card's older bytes over R2 (3/12)

Run nn6 (c9e16060 and the refresh fix): several title threads fault in the function that walks the 0x18-byte nodes the title keeps
at the end of each constant chunk (next, owner, count), reading through a node whose owner is garbage (read at 0xc, 0x7c0010, -1);
the node's address is the end of a chunk in R2 (the chunk's end less 0x18). Cause, from the code: the heap's buffer is now a
copy with a card side, so the shaders' declared writes over it (the world declares views of the whole heap) are noted
(`Shadow::gpu_writes`, `writing`) and landed into title memory by the relay, which merges what the card holds over the bytes
the title has. For the mapped part of R2 that is the title's own memory (card memory the title's CPU writes): the readback is older
than the title's last writes to its nodes, so it put old bytes over them. With the buffer placed (before the tail change) nothing
was declared or landed there. Fixed: both functions declare only the parts outside the mapped heap. The crash dump itself was not
opened (only its log); the cause is read from the code and from the stack's function. Not run in the game.


## The alternation of long and short frames, and VICTORY_LINE_SPIN (3/12, branch claude/alt-frames; analysis from existing logs, no run; the switch is compiled and unit-tested only)

What the series says (nn8-1203-1203-0850, PresentMon, 4,962 frames). A presents interval over 21 ms is 22 percent of the frames (1,093); in 253 of them the next one is under 12 ms, and the two add to 34.4 ms (two ticks of 16.67 plus 1): the late present is followed by the one the clock puts back on its grid, so the mean holds (18.13) and the lag-one correlation is -0.55. On the screen the same pair is a display interval of 20.6 ms, then 16.3. The card is starved in the long frame, not slow: GPU wait 3.6 ms in a long frame against 0.95 in the others; GPU busy 16.59 mean, display 18.13 mean, so 1.5 ms of every frame is the card standing with nothing to run, and that is the whole gap between 16.6 and 18.1.

Why the grid does not hold the frame. In the world every present arrives late to its tick: the flight counter `present_deadline.late_us` is 52 to 58 of 52 to 58 presents a second with 24 to 28 ms mean (dumps flight-6428-at-1, flight-8856-at-1 and the log's flight lines from the 6th second), so the 60 Hz clock is out of the loop; the title's present reaches the hold about 1.4 ticks after the tick its flip wait stood for. The frame is the cycle of the line thread: busy 14.1 to 16.1 ms a frame (queue::behind line, "that thread worked"), 0.0 to 0.1 ms with nothing in the line, 2.5 to 3.0 ms standing at entries not free to run (a fence, a memory value, a translation not met), together 17 to 19 ms, the frame time. Pace is the line's; a stand that runs long, or a burst of heavy submissions, delays every present behind it and starves the card (the flight line says 2.3 to 5.5 ms a frame idle between sends, longest 8 to 9.6 ms).

The cause that can be cut without touching the picture. Fence signals, new submissions and finished translations all wake the line at once (`behind::wake`, `line_moved`); only a memory value written by the title's own CPU announces itself to nobody. For those the line waits with a timed wait of 1 ms (`Lane::serve`), which on Windows comes back 1 to 2 ms later, so a value that lands early in the wait is found up to a millisecond late, and this thread is the frame's cycle. Count: 2.5 to 3.0 ms a frame standing, of which the part beyond the true wait is the lag; how much that is, is not known until the A/B (below): the stat of the spun time says it.

Switch. `VICTORY_LINE_SPIN=1` (off by default, live with `VICTORY_AB`; `VICTORY_LINE_SPIN_US`, default 1500): for the first 1.5 ms of a stand at such a wait the line thread looks at the line again every 20 us on its own core, then falls back to the timed wait. No byte moves and no order changes: an entry runs when the same checks pass, found earlier by up to a millisecond. Rules: 1 to 3 hold unchanged (no title memory is touched sooner than before; fences are set by the same landings). Cost: up to 1.5 ms of a busy core a stand on a thread at the highest priority (the line's frame stats print it as "spent looking again without sleeping"). Stats: the line's second stat line now ends with the ms a frame spun and the stands ended with an entry run a frame; counters of the flight line are the existing async_submit ones.

Not proven: that the stands are mostly memory values (the count by kind is not kept; the spun time and the stood ms a frame of the A/B tell), the size of the gain (guess: 0.5 to 1.5 ms of the line's cycle, so a mean of 17.9 toward 17, and the p95 follows the starved frames), and that the extra core use does not slow the title's threads (the PC runs 13 cores busy; read the title's CPU in the same run).

### R3 and R4 in the card's memory: what was proved, and the measuring step (3/12)

Read in the decompiler: the per-frame pool blocks the culling loop's records come from are made by the pool setup through the title's
external-allocations store (a handle table: a record of size and flags per handle, the address from the store's fixed-size slab, an
index with a lock-free free list). The bump allocator, the ring of bases and the setup were named before; the allocation that gives
the slab its bytes in R3 or R4 was not found by static reading, so the redirect of those pools to PC memory is not built (a layout
by address cannot do it either: a mapped heap under 32 MiB does not map, and the sampled blocks lie 4 to 16 MiB apart). Built, off
(it only counts): the "native r2:" line gives the watch path by 16 MiB of the heap (bytes asked of the write watch and bytes copied
out of title memory, MB a frame) and the sampler's blocks of 256 KiB that registers pointed at (top 12, with the register). The
ceiling of the step is the asking (2.45 ms) and refresh (3.94 ms) of the submit chain times the share of those bytes that lie in R3 and
R4 outside the named blocks; the share comes from the next run.

## The line's stands split by cause, `VICTORY_LATE_FENCE` and `VICTORY_TABLE_PREFETCH` (3/12, branch claude/lane-stands; analysis from existing logs and profiles, no run; compiled, gates run, not run in the game)

Where it stands (ls1-1203-1203-0906, steady half of the log, 139 stats lines): the line thread stands 1.90 ms a frame with entries in it (IDLE_STUCK), 1.49 ms of it spinning (`LINE_SPIN`), in 2.0 stands a frame that all end with an entry run: so a stand lasts about 0.95 ms and ends at a real event, not at a late look. The card idles 3.8 to 4.5 ms a frame between sends in the flight line of the same run. The counters "submissions that took nothing more along" say nothing here (0 for value, fence and translation: they count the joining of the next submission, not the stands).

What the stand can be, from the code (`Lane::step`, `Job::ready`): the oldest entry of each queue is looked at; nothing passes when each head is a fence not reached (`Job::Wait`: `fence::completed >= value`), a memory value not met and not met by a flight in the air (`Job::Value`: `late_met_known`), or a submission whose lists are not translated (`Job::Lists`). Values already go on behind a flight in the air that writes them (`VICTORY_LATE_WAIT`, the relay). Fences did not: a signal on a queue with flights in the air is not set at the Signal but put in the host's line behind them (`late_signal`) and set at the landing, so a queue that waits for it stood until the card had run the flights and the relay had landed them, and the card idled meanwhile because nothing was sent behind the wait. That is the one cause that is a gap by construction (the others wait for the title's CPU or for list threads), and the only one with a precedent for going on (the value wait). Not proven that it is the biggest: the count by kind was not kept.

Counters (always on, in the line's stats, a third info line "stands of that thread by what its oldest entry stood at"): ms a frame and stands ended with an entry run a frame by the oldest head's kind (fence, memory value, translation not done, anything else); the ms of stands where some head waited for a translation whichever was oldest; and the fence waits that went on ahead (`VICTORY_LATE_FENCE`). Read them in the base run first: they pick the biggest cause before the switch is judged.

`VICTORY_LATE_FENCE=1` (off by default; live with `VICTORY_AB=2,VICTORY_LATE_FENCE`; only with `VICTORY_LATE_WAIT` on, which the relay turns on, and not with `VICTORY_ASYNC_QUEUE`): a wait for a fence to a value that a signal already put behind flights in the air will reach counts as met. The part behind it goes to the card behind those flights on the one host queue, which is the order the wait asks for. The title is told what it was told, when it was told: the fence is still set at the landing. Rules: 1 holds (the part behind the wait is submitted, so the title has finished writing what it reads; what a flight's shaders may write and the part reads is held by the late points that every submission behind flights meets, `late_blocked` and `stale_under_flights`, not by this wait); 2 holds (nothing is told earlier; what we owe is settled at the landing as before); 3 holds (no byte moves). The marks of the wait are kept as a wait that was not met (`Accepted::fence(false)`: raised, no freshness claimed). `Lane::front` and `standing` no longer count such a wait as a stand, as they do not for a value met by a flight. Counter-case to watch: a wait on a fence the title's own CPU signals (not a queue signal) is not affected, because only signals in the host's line count.

`VICTORY_TABLE_PREFETCH=1` (off by default; live with `VICTORY_AB`): at `State::tables`, after the run of dynamic slots is taken, the cache lines of the slot state it fills (slot mutexes or the free slot words, the `owns` flags) are prefetched. The list threads' sampled profile (usn2-1203-0746, `u-list.txt`, NATIVE_R2=2): 12.2 % of all samples are self time in `State::tables`, 6.9 % the futex mutex lock, of which about 4.1 % are `HostHeap::keep_swap` under `constant_made_with`, `listed_write`, `mirror_inner`; the lock does not wait (the contended waits are separate rows, 0.1 % each), so it is a first touch of a line the last owner of the slot wrote on another core. `HEAP_KEEP_FREE` (swap on a word) was measured flat to worse (ag1, +0.20), consistent with the cost being the line and not the lock. Expected gain: small. The list threads' CPU has a slope of 0.02 to 0.03 ms of frame per ms (tried.md), so even 5 ms of CPU a frame is 0.1 to 0.15 ms of the mean frame; it matters only in the slow frames where the list threads are the long pole. Not repeated: TWIN_COPY, FOUND_BIG, VIEWS_PERSIST, TABLES_FAST, TABLES_INPLACE, TABLE_MEMO, TABLE_REST, HEAP_KEEP_FREE (all in tried.md).

Refuted while looking: (1) starting the translation earlier is already what the list threads do (the lists are translated beside the title's recording; the line's `Job::Lists` waits for `r.done()`); a stand at a translation is the list threads being late, which is CPU time (24 to 26 ms in the slow frames) and not a missing look. (2) Letting the line run what is free past a head that stands already happens across queues (`VICTORY_JOIN_QUEUES`, `Work::across`): the oldest ready head of any queue goes; what cannot go is the next entry of the same queue behind its own head. (3) A prefetch of the descriptor words the key loop reads would not help: they are read in order, 32 bytes apart, which the hardware prefetcher follows.

### The per-frame pools come from the first bytes of two regions of the graphics block (decompiler, 3/12)

The pool setup carves the pools one after the other out of two regions of the title's graphics block (the globals it reads are the
region bases the block's cutting stores, next to the chunk globals): pool 0 first, then pools 1 to 3 from one region and 4 and 5
from the other, each pool a ring of slots (count and slot size in two small tables; the ring of bases in a third, 24 bytes a pool,
advanced once a frame). The records the culling loop reads (64 bytes, count shifted by 6) are taken from pool 1 by the bump allocator
(pool index 1), with their bitsets. So the CPU-read span is pool 1's slots, three consecutive blocks at the start of one region: that
fits the sampled blocks (72-76, 92-96, 108-116 MiB from R2's first byte, 16 to 18 MiB apart) and not R3's first bytes (no look at
28-40 MiB). It also means a layout by address is possible after all: a PC-memory zone over pool 1's slots with a mapped heap on each
side of it, when each side is 32 MiB or more (the probe maps two heaps in two holes). Built, off (it only says): the stats line gives
each pool's slots, slot size and span in MiB from R2's first byte (title folder keys `r2.pools.bases`, `.sizes`, `.counts`), so the
next run names the zone to the byte. Not run.

### Reading ms2: asking is the cost, not copying; the allocator's last blocks are the CPU reads (3/12)

With R3 and R4 ordinary (ms2, 89486511): the write watch is asked about 217 to 231 MB a frame in every 16 MiB of R3 and R4 (about 1,900 MB a frame in all) and 14 MB a frame is copied out of them (the 176-192 figure was a counter overflow, fixed). So the asking (2.42 ms) and the refresh work behind it (4.51 ms) follow the asked range, not the bytes copied: a card arena over R3 and R4 would take most of both off the chain, up to about 6 ms less the part that stays asked. The title's CPU hits in the heap are the last 256 KiB block of R4 (173.75 MiB from R2's first byte: 13 + 11 + 9 + 7 + 4 hits, from the allocator's code) and the 169.75 block, besides the first 8 MiB (the gap, PC memory); the culling loop is out of the sample, since its pools lie in ordinary memory. Where the pools (the culling records) lie is what the next run's pool-span line says; the arena must end before them (`VICTORY_NATIVE_R2_ARENA_MB`, off) and the pools, with the last blocks, stay ordinary.

### VICTORY_NATIVE_R2_LAYOUT=wide: two mapped heaps around the pools (3/12, built, off, not run)

Spans from run ar0 (the title's pools, MiB from R2's first byte): pool 1 74 to 110 (the records the culling reads), pool 2 110 to 117.5, pool 3 117.5 to 147.5, pool 4 27 to 43, pool 5 43 to 45, and the allocator's last blocks at 169.75 and 173.75 (sampler). The layout keeps the card's mapped memory off all of them: the first heap from the gap (8) to 73, the second from 118 to 169 (51 MiB), the rest ordinary memory with a device-local copy under its tiles of the same reserved buffer (45 MiB between the heaps, 5 after). Title folder keys in half MiB: `r2.wide.a_end_half_mb` 146, `b_from_half_mb` 236, `b_to_half_mb` 338; each heap at least 32 MiB or the layout is refused with a line (the 29 MiB piece 45 to 74 stays ordinary: a heap under 32 MiB does not map). Made as one more heap in the second hole of the same closed address space (the probe's two holes); the second must map on its hole or the whole thing falls back. Everything that asked "inside the heap" is asked of two ranges now (`native_r2::segs`, `owns`, `owns_range`, `outside` with up to three outside parts, `wipe`, `seen`, `read`); the block's reservation gets one placeholder for each ordinary part (`block_holds`).
Ceiling, from ms2's "asked" by 16 MiB (MB a frame: 112, 228, 231, 229, 226, 217, 217, 217, 172 for 32 to 176; 92 for the gap's 0-16): about 1,940 MB a frame asked outside the mapped heap today (the arena ends near 40); the wide layout leaves about 700 (45 to 73 aside, 73 to 118 about 640, 169 to 174 about 60), so 64 % of the asked bytes go. Asking is 2.42 ms of the chain and the refresh 4.51 ms follows the asked ranges too (14 MB a frame copied only): at most 0.64 x 6.9 = 4.4 ms off the chain, of which the part the refresh spends on what stays asked does not come back. Risks, not tested: the title's splits and joins over the placeholders between and after the heaps (coalescing across a heap is answered for each outside part, as a split is), the second heap not mapping on its hole.
Constants (ar0 fills fell from 7,443 to about 10 a frame): the port's `VICTORY_PORT_CBV_CARD` reads a table's constant buffer inside a title buffer whose copy is on the card where it lies, with no fill; the heap's buffer has a card side now (the reserved buffer), whose bytes for the mapped heap are the title's own memory, so what the card reads is what the title wrote (no copy to go stale), and for the ordinary parts the copy the write watch refreshes before the list, as for any title buffer. The CPU reads of the heap are 0.0 a frame in ar0.

## wd1/wd2/bw0 (1203): the wide layout's load, and what the asking section is made of

Read from the logs (wd1, wd2, bw0), not from a run. The 24 frames over 50 ms in wd2 are not hitches of the play: wd2's
measure window (55 s after the start, 12:54:40) still held the last 4 s of a level load that ran 22 s at 9 to 10 fps
(12:54:22 to 12:54:44); wd1's load ran 21 s (12:52:01 to 12:52:22); bw0's ran 9 s at 30 fps (12:57:11 to 12:57:20) and
was over before its window. After the load wide is at 57 fps like narrow. No freeze line (250 ms) falls in the window;
the three freeze lines in the logs are the load's.
In the load, per frame: stale pass under flights 60 to 92 ms in wd1/wd2 against 11.9 ms in bw0; 'asking what was written'
60 to 98 ms for 270 to 410 calls (0.2 ms a call) against 10.5 to 12.8 ms for the same calls; faults opened under the shared
lock waited 165 to 378 ms a frame against 30 to 46 ms (same count of faults, 160 to 200). Prep sections 'asking the
write watch' were 2.2 to 2.8 ms in all three.
Cause (read in code): `Shadow::merge_under_writes_with` asked the write watch once for the first to the last of a
copy's busy ranges. In wide the busy ranges lie in the ordinary parts, on both sides of heap B, so the one asking held the
whole mapped heap; the kernel refuses it (not write-watched), and the question went to the guards, which walk the range and
change protections. In narrow the ordinary memory is one run and the same asking was one kernel call. Fix: the busy ranges are
asked in stretches, cut where a mapped heap lies between two of them (`native_r2::between`).
The asking section (`watch::ask_once`) is one call a submission (about 11 a frame, so 0.2 ms a call), made by the
submitting thread; its callers are the preparing of a submission and ask_line. Inside, the cost is per kernel asking
(GetWriteWatch, 0.4 us a call and 3 to 4 us for each 2 MiB table found written) and per refused asking (a span of the heap
over an arena was refused and halved until its parts answered). Fix: `gather_ranges` gives the spans in the parts outside the
arenas (`native_r2::outside`). The line 'the submissions' own askings per frame' (submissions, kernel askings, refused,
MB walked, ms) was only in diagnostics builds: it is now in every build, after the prep sections line.
Not measured: the gain of both fixes; the refused count of the asking section (it will be in the next log).


## wd4-1203: cutting the kernel askings (VICTORY_ASK_REGION, off)

wd4 (wide, load fix): 11.3 submissions a frame, 276 kernel askings (0 refused) over 945 MB for 906 MB of ranges given, 2.19 ms:
24 askings and 0.19 ms a submission, 8 us an asking. The ranges are dense (walked is 4% over given), so the 512 KiB gap
already joins what lies close; what is left is clusters far apart.
Built: `VICTORY_ASK_REGION=<MB>` (1 is 32; `VICTORY_AB=<s>,VICTORY_ASK_REGION` flips it in-run): pieces less than that far apart are one
asking whatever the page table, lone ranges too (it implies the merged runs of VICTORY_ASK_RUNS_MERGED). A walk of the pages between
costs 2-4.5 ns each, so a 32 MB gap (8,192 pages) is 16 to 37 us, about the 8 us call and its page-table flush it saves only when
the ranges between hold pages written; the A/B decides, and the gap in MB is the knob (try 8, 32). A page the walk finds written between ranges is
noted in the journal under the asking's number, as with the 512 KiB gap: a superset, rule 1 holds (every range given lies in a run
asked, and what the title writes after the asking is the journal's or the next asking's). A run over two reservations is refused and
halved (counted as refused in the line).
Counted (new, in the native r2 line, level 2): kernel askings and MB walked by 16 MiB from R2's first byte, "elsewhere" for the rest,
so the next log says which region makes the 276.
Not built, on purpose: reusing a submission's asking in the next submission of the frame. Rule 1: the title may write what the card
reads until it submits the list; a page written between two submissions' askings must be found by the second, and the asking that
stands ends with its submission (ask_once_end). Where submissions are joined in one group (VICTORY_JOIN_PARTS) the group already
asks once. A reuse would need the journal to say nothing was written in between, which is the question the second asking answers.
What refresh 3.86 ms does per call (wd2 lines, 12:55:20): 10.1 front refreshes calls at 3.91 ms (0.39 ms a call); in front of the steps
9.1 flushes with 8,107 copies (about 890 copies a flush, 0.48 us a copy), 21,375 refreshes a frame run by run_deferred, 595 gpu writes declared. It is
the walk over the copies of the lists (find the page, compare, note the runs), not asking: asking inside refreshes is 0.26 ms of the 'asking what was written' line.
Not measured: the gain of the switch.

## ar32 and the refresh pass (rejected: no switch built)

ar32-1203-1203-1034: VICTORY_ASK_REGION=32 is worse (p95 +0.37, submit thread +0.77 ms); parked in tried.md.
The refresh pass (wd4 lines): front refreshes 11.2 calls 3.5 ms (0.31 ms a call), 9.7 flushes with 7,676 copies (about 790 a flush, 0.45 us a copy
all in), 22,636 refreshes a frame run by run_deferred. The cheap check asked for exists and is on: the per-copy memo
(`Shadow::nothing_new_since`: the range and the asking it was found clean at, against the journal's groups table by one load per 256 KiB,
`noted_since`), used first in every flush by VICTORY_REFRESH_MEMO=1 and VICTORY_CLEAN_FAST=1 (both in the launcher), on the submitting thread for
flushes up to 256 spans (`drop_known`), on the threads in runs of 32 above that. refresh.rs measured 92 % of a front's spans copy nothing at about 1 us.
Skipping the copies already looked at by an earlier submission of the frame is VICTORY_MARKS, off since 1/12 for the vanishing of hair and foliage.
Rejected on the owner's rule (predict before building): a lock-free read of the memo saves one uncontended mutex (about 20 ns) a span,
7,676 spans a frame is 0.15 ms of work spread over the threads of the flushes, under the 0.3 ms line. Batching the walk by region: the 92 % are
cheap already (about 1 us), the rest are the 8 % that copy (500 spans, 57 MB a frame), real bytes. No switch built.
Counted (new, no switch): the native r2 line says, by 16 MiB, the spans of the front's refreshes looked at by the memo and those told clean (one look in 16).


## Translated shaders on the card: what a replay says (3/12, claude/card-shaders, replay only, no game run)

Method: `victory replay` of rec1203/capture-2 and rec1202/capture-3 (quick-diag, `--buffers vram --only-buffers "name=bytes a submission sends up"`, median of 13, `--compare --shaders` / `--shaders-b` over folders made by `--retranslate` with `VICTORY_HOST_MAX_WAVE=32 VICTORY_HOST_RDNA=0`; card lock held). Same exe, same session, both arms retranslated by this build.
- Mesh declared maxima are not a lever. All 145 mesh programs of capture-2 declare 128 threads, 128 vertices, 128 primitives and the prologue sets the declared counts (the "shortcut" noted in `mesh_prologue`). Halving both maxima on every mesh program (timing probe, picture not kept): indirect mesh draws 2.86 -> 3.01 ms, frame 16.36 -> 16.71. No gain, so passing the program's own counts is not worth building.
- Cost by program size: 1,174 compute commands of small programs cost 2.5 us each (the dispatch floor), mid-size 5 to 8 us, no clear slope with code size; the launch floor and barriers dominate, not codegen.
- `VICTORY_LEGACY_MUL_PLAIN=1` (new, off): the non-RDNA legacy multiply (zero guard: two compares, an or, a select) becomes a plain multiply. Capture-2: 16.10 -> 15.23 ms, and swapped arms 15.92 vs 16.88 (about -0.9 to -1.0); capture-3: 18.94 -> 17.90 ms (-1.04). Picture blake3 equal to the presented one in every arm (218f02ad8118fab4 capture-2, 58c417dc0a39a5dc capture-3). Not exact: 0 times infinity or NaN gives NaN where the console gives 0, and a zero product keeps its sign. The frames' pictures do not show it; other frames are unproven.
- Proof-based elision (guard left out only where operands are proven finite or equal, as the RDNA form does): 1,117 of 1,254 programs change, frame 15.85 -> 16.03: nothing. Removed again.
- The view-heap index clamp (one umin per heap access) is already absent in `--retranslate` (view limit 0); not measured apart, one ALU op an access.

- Why the guard costs, and an exact form (3/12, capture-2 and capture-3, replay). Gain by program (plain vs guarded, same frame): 776d lighting compute 0.66 -> 0.52, a mesh pair 0.29 -> 0.24, e71c compute 0.21 -> 0.16, another mesh pair 0.18 -> 0.14: the top 10 programs hold 0.39 of the 0.64 ms of that run, the rest is spread over hundreds of pixel and compute programs. Census of the legacy multiplies translated for capture-2 (702,449 sites): 469,387 with no proof on either operand (loaded or phi values), 81,827 with a finite nonzero constant factor, 65,768 with one bounded operand, 56,048 of x times x, 29,419 with both bounded. Only the last three plus the constants (about 24 %) are provable.
- Cost model: guarded legacy multiply is FMUL, FSETP, FSETP.OR, FSEL, then FADD (5 ops) where plain mul + add is one FFMA; the select between the multiply and the add blocks the driver's contraction. An exact form that keeps FFMA (a' = z ? 0 : a, b' = z ? 1 : b, then a'*b' + acc: product +0 on a zero, so 0 * inf is 0 and the sign is +0, as the console) costs FSETP, FSETP.OR, FSEL, FSEL, FFMA, also 5 ops. Replay of that form on the add-fed legacy ops (fmac_legacy, fma_legacy), capture-2: 16.06 -> 16.10 ms, blake3 218f02ad8118fab4 both: no gain, as the count says. Plain multiply on those ops alone: 18.63 -> 18.06 in a noisy session (a game ran beside), so about half the gain sits there. No exact form below 4 ops exists: a zero test on each operand is needed because 0 times inf or NaN must be 0, and only a test of the operands, not of the product, tells it.
- Exact elision covers at most the 24 % (the sign of a zero product fixed by adding +0.0): ceiling about 0.2 ms by the share, 0.18 ms measured in the inexact proven form (15.85 -> 16.03, noise +-0.25). Under the 0.3 ms bar: not built.
- Lead for the owner (not proven): the same HLSL compiled for the PC build of the title has plain float multiplies, so a title that ships on PC tolerates IEEE zero times infinity; that is an argument for `LEGACY_MUL_PLAIN`, not a proof, and the live picture check decides.

### VICTORY_LEGACY_MUL_PLAIN live pair (3/12, flight e499dba9 PGO, street save, PresentMon 90 s, separate runs)

| run | switch | screen p50 / p95 | card busy p50 / p95 | CPU busy p50 / p95 |
|---|---|---|---|---|
| lm1-1203 | MUL_PLAIN=1 | 19.53 / 28.75 | 15.61 / 17.00 | 18.89 / 28.25 |
| lm0-1203 | off | 18.02 / 25.77 | 16.76 / 18.08 | 17.69 / 25.46 |

The card's gain of the replay holds live: -1.15 ms busy at p50, -1.08 at p95. The screen did not follow: the frame is held by our CPU side (CPU busy above card busy in both), and lm1's CPU side was 1.2 ms slower at p50, which the switch cannot cause (it changes only the card's code); lm1 ran first, so a colder start or the scene's spread between separate runs is the likely reading, not proven. The switch stays off: it is not exact (0 times inf or NaN gives NaN, not 0). An exact form that keeps the gain is being built (VICTORY_LEGACY_MUL_EXACT).


### Range test for the steps' refusals, model only (claude/prep-lane, 3/12)

The model gained two verdicts per group (host/prep.rs): `ranged` (the two refusals about steps that write title memory become a range test: the destinations of the title buffer copies of one group against the refresh spans of the other, both ways; a step of ours that may write anywhere, `Step::Run`, always refuses) and `ceiling` (those refusals gone; a wait, a present, refreshes to come and reads stay). Two new lines of the frame log: "prep model, range test" and "prep model, ceiling". Arithmetic from wd4-1203-1203-1020 (11.3 groups a frame, 4.8 admitted, 3.3 + 3.2 refused by steps, sections head 1.16, asking 2.66, stale 0.62, refreshes 3.86, steps 2.52, declares 0.10, send 2.12): the chain that cannot overlap is 1.16 + 0.62 + 2.52 + 0.10 + 2.12 = 6.5 ms, the parallel part 6.5 ms. With every group admitted: 2 workers about max(6.5, (6.5 + 6.5) / 2) = 6.5 ms, 7.7 with the parallel parts 35 % dearer ((6.5 + 8.8) / 2); 3 workers 6.5 / 6.5. Against 13.0 serial and 11.9 with today's 4.8 admitted: a ceiling of 5 to 6 ms of line, estimated from section means (not measured by group). What the range test passes is not known until a model run gives the two new lines.


### Range test: the run, and the CPU the lanes would take (claude/prep-lane, 3/12)

Run prepr2-1203-1205 (release log filter lifted; quick ab build, `VICTORY_PREP_MODEL=1 VICTORY_PREP_OTHER_QUEUE=1`): 11.3 groups a frame; the range test admits 8.1 (the steps' refusals fall to 0.0 and 0.4, 2.6 read what the one before writes); the line 12.5 -> 10.9 ms with 2 workers (12.9 with the parallel parts 35 % dearer, a loss), 8.5 with 3 (10.1). The ceiling line is the same.

CPU the lanes take, from the sections of that run (asking 2.46 + refreshes 4.13 = 6.6 ms a frame move off the submit thread; they are not new work). New work: the 35 % of the model's contention, 2.3 ms; the hand-overs, 11.3 groups x 4 gates x 0.05 ms = 2.3 ms; a parked wake instead of a spin up to 1.3 to 2.0 ms (the number findings has for a plain mutex wake). Sum 4.6 to 6.6 ms of a frame of 18.7 ms, 0.25 to 0.35 logical CPU; at 0.6 to 1.0 ms of frame per CPU taken (fcburn2) that is 0.15 to 0.35 ms. Threads: two new lane threads (`victory-prep-lane-N`, 3 workers means the submit thread and two more). They cannot be the `shadow::wide` helpers: a lane waits on tickets for the group before, and a wide helper that waits would stop the fork-join its own lane calls; the lanes call `wide` as any submitting thread does. Net prediction for 3 workers: 2.4 ms of line (dearer number) less 0.15 to 0.35 ms: about 2 ms, above the 1 ms bar; 2 workers dearer is a loss and is not built.

The model now also refuses a group whose refreshes touch what the group before's shaders write (hazard 2, answered by refusal in place of virtual declares) and counts it with the reads; the dispatcher needs that, so the number it can have is read from one more model run before it is built.


### Verdict (prepr3-1203-1209, 3/12): lane not built

With hazard 2 refused, the range test admits 4.5 of 11.3 groups a frame (prepr2 without it: 8.1). Line 11.7 -> 11.2 ms with 2 workers (13.1 dearer), 9.6 with 3 (11.3 dearer): 0.4 ms at best, against 0.15 to 0.35 ms of CPU a frame for the lanes; net about 0.1 ms. Parked in tried.md. The only way back to the 8.1 is virtual declares (the refresh of k+1 skipping the ranges k's shaders will write, at T-B); that code is the hazard that guards the submission lock and its gain is a model number (2.4 ms of line before CPU), so it waits for a reason to measure it.

## The slow 5 percent of lm0 (3/12, claude/next-ms; analysis of lm0-1203-1203-1151 and its flight dump, no run)

PresentMon, 4,609 frames after the first 300 (all "Composed: Flip"): MsBetweenPresents p5 11.1, p25 15.7, p50 18.09, p75 21.0, p90 24.0, p95 25.90, p99 30.6. Display changes come in steps of 6.25 ms (the panel runs 160 Hz): 12.5 in 19 percent of the frames, 18.75 in 67, 25 in 11, 31.25 in 1.7. Means of n frames: 2 frames p95 23.05, 4 frames 21.83, 8 frames 21.61. So of the 25.9, about 2 ms is the scene (slow stretches, which hold for 8 frames and more) and 2.9 is the long and short pairs (lag-one -0.46; a frame over 24 ms comes after a 15.5 and before a 16.7 on average).

Budget, the slowest 5 percent against the median 10 percent (frames 45 to 55 percent):

| ms | slow 5 % | median | difference |
|---|---|---|---|
| between presents | 28.92 | 18.09 | +10.83 |
| GPU busy | 17.81 | 16.88 | +0.93 |
| GPU wait (card idle) | 6.70 | 0.90 | +5.8 |
| CPU busy (PresentMon) | 28.49 | 17.76 | +10.7 |
| in the Present call | 0.29 | 0.32 | 0 |

The slow frame is 10 ms of starving card, not of slow card work. In the 142 frames of the dump, the slowest fifth (23.6 ms) against the middle (18.3): each list thread 21.7 to 22.0 ms in "translating a list's calls" against 16.4 to 16.8 (52 spans a frame, 0.30 ms mean, 2.2 ms of gaps); the line's joined submissions 15.4 against 13.1; the relay's copies landing 7.4 against 6.2; heap-sync records 4.5 against 3.3; our submissions on the card 4.6 against 3.7; the title's Present waiting for the one before it to be sent 1.79 against 0.47; the send thread's ExecuteCommandLists 9.43 against 9.68 (same); the title's own spans under the dump's threshold (XMemMapPhysicalPages 0.60 against 0.65) the same. Everything the layer does is stretched together by 1.3, the list threads most (+5.5 ms, they are the pole of the log's flight lines: 21 to 27 ms of 22 to 27). That is CPU wait for a core (14 of 16 logical CPUs busy; the list threads hold about 15 ms of CPU of 25 wall in slow frames, free-cores notes), not a section that grew. The per-second logs agree: across 122 world seconds the frame mean has r 0.40 with translated calls, 0.44 with views made, 0.46 with fills and with refreshes, 0.78 with the ms title threads wait on the guards' shared lock (a symptom of load), and no single section above 0.67.

Not seen before: the send thread spends 9.1 to 9.7 ms a frame inside `ExecuteCommandLists` (9.8 calls, mean 0.93 ms, up to 6.1), half of the frame, the same in slow and median frames. It is driver time on one thread and does not explain the slow frames; it is the reason the send thread is 12.7 ms of 18 busy.

Verdict: nothing predicts 1 ms of screen p95 that is not already in tried.md; see the lines added there (3/12, claude/next-ms). The card is idle in the slow frames because the CPU chain (list threads, then the line) ends late, and what stretches it is the machine's 14 busy logical CPUs. Only less CPU in total moves it, at 0.6 to 1.0 ms a logical CPU, and no site of the layer offers one. What can settle the slope at a release frame's level, which fcburn2 measured only at 45 ms: `VICTORY_BURN` needs a diagnostics build; one in-run A/B with it on a release-like quick build would say whether a CPU is 0.2 or 1.0 ms here.


## The price of a logical CPU on a release-like build (burnq-1203-1325, 3/12)

Quick build with the `ab` feature (`VICTORY_BURN` now built there, its CPU in the line thread's stats), `VICTORY_AB=1.2r,VICTORY_BURN,VICTORY_BURN_MORE`, `VICTORY_BURN=4`, 150 s, 72 pairs, level 21.2 ms (p95 26.3). Each switch adds two spinning threads at our helpers' priority; they got 33.7 and 34.3 ms of CPU a frame (about 1.6 logical CPUs each pair).

| per switch | p50 | mean | p95 |
|---|---|---|---|
| VICTORY_BURN | +1.45 ± 0.12 | +1.50 | +1.86 ± 0.23 |
| VICTORY_BURN_MORE | +1.43 ± 0.12 | +1.52 | +1.62 ± 0.23 |

So a logical CPU taken costs 0.9 ms of median frame and 1.0 to 1.2 ms of p95 here (fcburn2's 0.6 to 1.0 on a 45 ms diagnostics frame holds), about 0.045 to 0.055 ms of p95 per ms of CPU a frame. The list threads' own CPU did not move (94.3 ms a frame), the submit line went down 0.37 ms: the cost is waiting for a core, not more work. Consequence: any cut of CPU of the process (ours or the title's) of 20 ms a frame is worth about 1 ms of p95, wherever it is, and any spin or poll we add costs the same.


## The CPU census of our threads, and why no switch is built (3/12, claude/cpu-cut; analysis of burnq-1203-1325, usb0-1203-0744 and the code, no run)

Scope: our threads (submit line, relay and landing, send, helpers, wide pool, line, flight) and every spin or poll of ours. The title's threads and the list threads are other branches' work.

CPU a frame by group, the 40 base phases of burnq (no burn on, the A/B line's own groups): list 94.1, submit 13.7, wide 8.7, ours 26.6, rest (the title's threads) 102.6; total 245.6 ms, 12.1 logical CPUs at 20.3 ms. (The 278.7 of the burn phases has the burn threads in it.) Ours is 49.0 ms: 20 percent of the process.

What the 49.0 ms is made of (usb0 profile, inclusive shares of the running samples of each class; the shares overlap, they are not a partition):
- submit line (13.7): the line's own work, not waiting. GetWriteWatch 14.6 percent (2.0 ms, the kernel's askings, tried to death in tried.md), `shadow::wide` 20 percent (the fork-join, its helpers are the "wide" 8.7), the wakes of those helpers (`NtAlertThreadByThreadIdEx`) 4.6 percent (0.6 ms), refresh and copies the rest.
- wide (8.7): the helpers' memory copies and compares of the refreshes and merges; not profiled in usb0 (its thread class is not in the files). The wake and park share of it is not known: the new per-thread-name line says.
- ours (26.6): land pool helpers 31 percent (8.3 ms: `piece_at` 17 percent inclusive, merges of what the card wrote back, 7.5 MB a frame in 343 pieces, memory bound), the send thread 22.5 percent (6.0 ms: the driver's `ExecuteCommandLists`, 9.8 calls, 0.93 ms mean), the relay 21.7 percent (5.8 ms, overlaps the pool), XMA decoding of the audio thread 5.6 percent (1.5 ms, fixed a second, not a frame: 0.08 of a CPU), texture read-back landing 4.8 percent (1.3 ms).

Spins and polls of ours, ms of CPU a frame, from the stats lines of burnq and the code:
- `VICTORY_LINE_SPIN` (on in the launcher): 2.45 ms of the line thread looking again every 20 us at a memory value (stats line, "spent looking again without sleeping"). It is the latency cut of 3/12 (alt-frames); taking it out gives 2.45 x 0.05 = 0.12 ms of p95 and loses what it was built for.
- Present hold spin (`VICTORY_PRESENT_SPIN_US` 600, `PRESENT_DEADLINE`): at most 0.6 ms a frame (one present a frame), 0.03 ms of p95.
- `wait_taken` (the send thread's tails, 50 us spin before the condvar): 3.4 waits a frame, at most 0.17 ms.
- `VICTORY_WIDE_SPIN` default 0 (no spin), `WIDE_LAZY_WAKE` off (its 40 us look not run), `MAPPING_SPIN`, `stale_beside` (30 us) off or rare: under 0.1 ms.
- The land pool, the relay and the send thread park on `WaitOnAddress`/events (profile: 69 percent of the class's samples are `ZwWaitForAlertByThreadId` in `Pool::help`, 1.9 percent a wait in `relay_worker`): no polling loop.
Sum of what spins and is ours: about 3.2 ms, 0.16 ms of p95 at 0.05 a ms. Under the 0.3 ms bar.

Work (not waiting) of ours that could go, none of it free of the picture or the order: the send thread's driver time is one thread's wall (the card's queue) and the per-call fixed cost of `ExecuteCommandLists` is not known (mean 0.93 ms a call is the list's content, not the call; merging sends is `JOIN_*`, tried); XMA 1.5 ms is the audio, real time; `piece_at` and the copies are bytes (rule 3: a byte moves once); GetWriteWatch is the kernel and serial. To reach 0.3 ms of p95 ours needs 6 ms of CPU out of 49 (12 percent); no site is above 2.5 ms except the ones that are work.

Built: the A/B phase line now ends with "by thread name" (every thread with 0.3 ms a frame or more, numbers at the end of the name left off, a thread with no name by its id, most first). It names what is inside list, submit, wide, ours and the title's "rest" in the same run, so the next cut is chosen with a number for each thread. No switch of CPU is built: none predicts 0.3 ms.

The run: `VICTORY_AB=1.2r,VICTORY_LINE_SPIN,VICTORY_PRESENT_DEADLINE` (the two spins of ours that exist; the line says what each costs in CPU and in frame).


## The list threads' CPU re-ranked at 0.05 ms of p95 per ms (3/12, claude/cpu-lists; census of uswide-1203-1334 and usb0-1203-0744, no run)

Base: the list threads' sampled stacks of the default exe (uswide: running 9,238 of 14,324 samples, percentages of the running ones; 94 to 104 ms of CPU a frame, 225 lists, 4,057 indirect executions and 3,972 draws a frame, burnq counters). At 0.05 ms of p95 per ms, 6 ms of CPU is the 0.3 ms bar.
- State::tables 65 % inclusive, 12 % self (cold reads of the title's descriptor records, about 180 ns a slot over some 70,000 slot reads); ListViews::build 13 to 16 % (buffer_srv 7.5 to 9.3, driver frames inside); readable 12.5 to 13.6; card_fill_at 8.3 (uswide, NATIVE_R2=2 wide: one CopyBufferRegion on a list of copies for every constant buffer a table names, 10,000 a frame); mutex frames 6.6 self (first touches of lines other cores wrote, not waits); shadow::lookup 6.6 to 7.2; mirror_inner 3.7; close_bookkeeping 4.0; indirect_arguments 3.5; root_srv_table 4.2.
- New and built: VICTORY_CARD_FILL_ONCE=1 (off, live with VICTORY_AB). card_fill_at made the copy for each table that names a constant buffer, with no memory of the ones the list made already (the fill_scratch path has one). The copies run in front of the list after the title submitted, so asks of the same (address, length) while the list's epoch stands read the same bytes: one copy answers them. Prediction: 8.3 % of 94 ms is 7.8 ms; the share that repeats is not counted yet (the native r2 line gives it as "answered by one made before"); at a third, 2.6 ms of CPU and as many small copies off the card (about 0.13 ms of p95 and some card time); at two thirds, 5 ms. It goes into the stack because it costs one lookup a fill.
- Existing, compiled, never run with the CPU as the wall, so the verdicts of tried.md (measured when the card was the wall, slope 0.02 to 0.03) are open again: VIEWS_PERSIST (74 % of the views made were made before, tf2; buffer_srv 7.5 to 9.3 % of the samples, so 5 to 6 ms of CPU after the stamp checks, 0.28 ms of p95; FOUND_KEEP is on in the launcher now, so the stamp does not move at each copy as it did in ag1 where it lost +0.17); TABLES_FAST stays out (its texture stamp moves every two frames, cpuf2); FOUND_BIG (24,000 walks of the buffer map a frame of 58,000 asks; 2 ms, 0.1 ms); TWIN_COPY (at most 1.6 ms); TABLE_PREFETCH (first touches of the slot lines, 1 to 2 ms); LIGHT_LOCKS (under 1 ms: the lock is a first touch, not a compare-exchange).
- Rejected on paper: raw twins skipped for pipelines that read none (13,100 twins a frame at 140 ns is 1.8 ms, and 0.5 after VIEWS_PERSIST); TABLE_KEY_WANTED (+0.19 in ag1, reads 23 % fewer slots, 1.5 ms); one hosted_as look for the three of a texture (1.5 ms); a lighter looked_at (1.5 ms, the dedupe is there); ROOT_SRV_FAST (the views are made once a list, the Arc count is what it saves). None passes 6 ms alone; the only mass left in these threads is the cold memory of the tables, which only fewer tables (the title's draws) remove.
- Run: TGTDIR=/e/cargo-build/vt-cpulists CAPTURE_LOG=warn,victory_gpu=info AT=70 bash /d/VIctory-data/abrun.sh cl3 150 "CARD_FILL_ONCE VIEWS_PERSIST FOUND_BIG TWIN_COPY TABLE_PREFETCH LIGHT_LOCKS" VICTORY_FULLSCREEN=1 VICTORY_KEEP_ASPECT=1 VICTORY_SCREEN_SWAP=1


## The list threads' switches at the new price of a CPU, in-run A/B cl3-1203 (3/12, claude/cpu-lists)

Quick ab build eae2ad65, `VICTORY_AB=1.2r` over six switches, 150 s, 73 pairs, level 18.8 ms (p95 23.9). ms, ± one standard error:

| switch | p50 | p95 | process CPU a frame | list CPU a frame |
|---|---|---|---|---|
| CARD_FILL_ONCE | -0.27 ± 0.10 | -0.26 ± 0.10 | -2.33 | -2.48 |
| VIEWS_PERSIST | -0.04 | -0.14 | +0.89 | +0.17 |
| TWIN_COPY | +0.02 | -0.13 | -0.38 | -0.88 |
| TABLE_PREFETCH | -0.04 | -0.12 | -0.67 | -0.57 |
| LIGHT_LOCKS | -0.03 | -0.03 | -0.33 | -0.47 |
| FOUND_BIG | +0.22 | +0.24 | +0.92 | +0.96 |

`CARD_FILL_ONCE` is the one clear gain, larger than its CPU alone predicts (2.3 ms of CPU at 0.05 is 0.12 ms; the rest is fewer copies on the card's copy list and 0.2 ms less on the submit line). Picture, one video run with the switch alternating (cfo1-1203-1345, 90 s): 0 pops in 1,353 frames off and 1,402 on, ferns absent 0, pot plants 24 frames in 10 stretches (the level of the runs before), no warning. On in the launcher. The others are within two errors of zero and stay as they were; `FOUND_BIG` is worse again.


## VICTORY_LEGACY_MUL_PLAIN breaks the picture live (mp1/mp0-1203, 3/12)

Two video runs of the PGO exe of main 9e095e56, 90 s each, street save: with the switch (mp1-1203-1353) 2 bad frames in 2,665 distinct (0.75 per 1,000), at 34.4 s and 79.1 s, each a frame where the palms, the trees and the bushes behind the character are gone (pop-0.png and pop-1.png of the run); without it (mp0-1203-1356) 0 in 2,843. Both replay captures were byte-identical with the switch, so the fault is in frames the captures do not hold (a zero times an infinity or a NaN that the console's multiply turns into zero, read by culling or visibility). Rejected: the guard stays. The card's -1.1 ms needs an exact form, and the card-shaders work found none that keeps the gain.


## Fewer or busier CPUs: VICTORY_CPUS and VICTORY_ADAPT (3/12, claude/weak-cpu; compiled, gated, unit-tested; no game run)

Case: a player on 8 cores / 16 threads (Zen 3), CPU 97 percent busy, card 44 percent. Our census (burnq-1203-1325): 245.6 ms of CPU a frame, 12.1 logical CPUs at 20.3 ms, 14.7 at 16.7 ms: the list threads 94, the title's 103, ours 49. On 8 logical CPUs the demand does not fit whatever the thread counts are; only less CPU in total moves it. The slope per ms of CPU a frame is about 0.8 / N of p95 (0.05 measured at 16, so 0.10 at 8).

Built:
- `VICTORY_CPUS=<n>` (off): `cpus::limit_from_env`, after the log starts and before any thread of ours works, sets the process's affinity to `n` logical processors, whole cores first. The title's own hard masks (`SetThreadAffinityMask`, `SetThreadGroupAffinity`) are cut to them (`cpus::fit`), as on a PC that only has them. The log says "the process runs on fewer logical processors". Separate runs only: the mask is set once at start.
- `std::thread::available_parallelism` does not see an affinity mask on Windows (probe: set 0xFF, still 16). Every count of threads of ours now asks `cpus::logical()` (min of both): refresh, land, pipeline workers, wide, DirectStorage readers. Same number when nothing is set.
- `VICTORY_ADAPT=1` (off; the spins are live with `VICTORY_AB=..,VICTORY_ADAPT`, the readers' count is read once from the variable): `cpus::saturated()` is true while the busy time of the process's processors (per-processor counters of the system, one look every 0.5 s by whoever asks first) is 92 percent or more, until it falls under 85. While it is, the line's spin (`VICTORY_LINE_SPIN_US`, 1.5 ms) and the present hold's last spin (600 us, time-critical) are a third. With the variable set and 12 logical CPUs or fewer, the DirectStorage readers are half the CPUs (2 at least), not all. The log has a line at each change and each 30 s: busy permille, saturated samples of samples.

What each count is at 16 and at 8 logical CPUs (read in code): list threads 6 and 6 (launcher; `VICTORY_THIN_THREADS`, 8 in code); wide helpers started 8 and 4 (base 4 and 2 work); landing 4 and 2; pipeline workers 8 and 6 (lowest priority, 32 GB rule); DirectStorage readers 16 and 8 (normal priority; 28.7 ms of CPU a frame in the loading phase of cl3, 1.6 to 2.6 in play); fixed whatever the CPUs: beside 2, warm 2, front 2, uploads 2, texture reads 2, mapping, relay, send, submit, late-wait. Nothing was counted for 16 CPUs only except the readers; the others scale already.

Predicted gain on 8 logical CPUs (0.10 ms of p95 per ms of CPU), per item, none run:
- line spin back-off: 2.45 ms of CPU a frame spent at 16 CPUs, a third left saves about 1.6, so 0.16 ms; it gives back part of the alt-frames latency cut, so the net may be zero.
- present spin back-off: 0.6 to 0.2, 0.4 ms of CPU, 0.04 ms.
- readers' count: CPU in total the same, predicted 0 in play; it only matters while loading or streaming. Unproven.
- sum 0.2 ms, under the 0.3 ms bar of the noise: the run says whether the model of the slope is wrong at 8 CPUs; it is not a promise.
At 16 CPUs on our PC the process is 14 of 16 busy (87 percent): under the 92 percent mark, so the switch should do nothing there; that is the control.

The driver's background thread: in cl3 the "D3D Background Thread" CPU a frame is 0.4 to 2.7 in nine of ten phases and 14.4 in one (phase 9, 47 frames, 1,095 draws, new pipelines being first bound at frame 2087). The same run says "host pipelines all made made=0 loaded=1728": every pipeline of ours came from our library, nothing compiled by us. So the 14 ms is the driver's own work at first use of a loaded pipeline (or its shader cache missing), not our compile. Not measured: the size of the NVIDIA DXCache on this PC (docs/measuring.md: it stops keeping entries when full and the driver recompiles each session); a new player has an empty library and an empty cache in the first session, and then our workers (6 on 8 CPUs) and the driver's compile at play time. A fresh-cache run (VICTORY_CACHE_DIR to an empty folder) at 8 CPUs would show it; not asked yet.

Runs (one each, 150 s; the A/B names are live switches):
```
TGTDIR=/e/cargo-build/vt-weakcpu CAPTURE_LOG=warn,victory_gpu=info AT=70 bash /d/VIctory-data/abrun.sh w16 150 "ADAPT WARM_AT_CLOSE FRONT_AHEAD" VICTORY_FULLSCREEN=1 VICTORY_KEEP_ASPECT=1 VICTORY_SCREEN_SWAP=1
TGTDIR=/e/cargo-build/vt-weakcpu CAPTURE_LOG=warn,victory_gpu=info AT=70 bash /d/VIctory-data/abrun.sh w8 150 "ADAPT WARM_AT_CLOSE FRONT_AHEAD" VICTORY_FULLSCREEN=1 VICTORY_KEEP_ASPECT=1 VICTORY_SCREEN_SWAP=1 VICTORY_CPUS=8
```
w16 is the control (ADAPT should be 0). w8 reads ADAPT on the spins, and whether the two speculative helper pools (warm, front) help or cost at 8. Read in the log: the "fewer logical processors" line, the "(VICTORY_ADAPT)" lines (is it saturated at 8 at all: if saturated samples are few, the switch had nothing to do), and the "by thread name" CPU. Optional third, separate runs for the readers' count and list threads: `VICTORY_CPUS=8` against `VICTORY_CPUS=8 VICTORY_ADAPT=1` (and `VICTORY_THIN_THREADS=4` at 8).

## claude/ram-32: census of the process's memory, 32 GB PCs (3/12, read from logs and code; no run yet)

Split with claude/ram-title: this section holds OUR memory (copies of title memory, upload heaps, write watch, our caches and pools, the PC memory the card maps). The title's own memory (page pool, console heaps, textures in both places, streaming staging) is the other branch's. Marks: [seen] in a log, [code] read in code, [inf] inferred.

**The PC is at the player's level already** [seen, profile/*/report.md and mem.txt, 40 runs of 3/12]: available 3.9 to 6.8 GB of 32 during every capture, pages input 0.5 to 7.0 thousand a second, system commit 38 to 45 GB of 47.9. Process: working set 17.6 to 19.8 GB, commit 19.4 to 21.4 GB, private working set 8.0 to 10.3 GB, card dedicated 7.6 to 8.6 GB, shared (PC memory the card maps) 2.1 to 3.8 GB. So 9 to 10 GB of the working set is mapped (shareable) pages, not private.

**Memory map of memcen3-1203-0631 (diagnostics, street save, 100 s in; committed MB / MB in memory, one page in 16 sampled)** [seen]:

| Kind | Committed | In memory | Whose |
|---|---|---|---|
| the title's heaps (private, console addresses) | 3,069 | 1,609 | title |
| views of the title's pages (mapped, console addresses) | 9,118 | 3,648 | title |
| process heap segments | 1,706 | 1,652 | ours and the runtime's |
| windows of title memory, 4 MiB allocations | 87 | 75 | ours |
| write-combined (buffers shared with the card) | 10,800 | 5,542 | ours and the driver's mirror |
| other private allocations of 1 MB and more | 3,802 | 3,682 | ours and the driver's |
| files and other mappings at host addresses | 9,906 | 5,492 | driver cache files, our pipeline library, other views (not split yet) |
| programs and libraries | 673 | 255 | |

Write-combined by block size [seen]: 456 of 8 MiB 3,556 MB; 48 of 64 MiB 3,072; 63 of 32 MiB 1,988; 1 of 1 GiB 1,024; the 32 and 64 MiB ones are largely the driver's commit mirror of card allocations (probe-wc, 30/11: committed, little touched). Private non-write-combined: 3 of 1 GiB 1,707 MB (the driver's reservations for pipelines and list memory, nearly all touched), 87 of 8 MiB 687, 1 of 251.6, 1 of 174 (the title heap's CPU snapshot), 1 of 174 write-combined (its card-visible twin).

**Our mapped buffers by maker (6,703 MB committed, 5,865 MB in memory)** [seen]:
- host copies of title memory, card-visible PC memory ("card, mapped (block)", shadow.rs:778): 355 allocations 3,002 MB (2,933 in memory); 6,189 buffers and 4,120 MB made in them over the run, 3,495 copies 3,128 MB alive. This is the "3.4 GB of PC memory the card maps" (shared usage 3.4 to 3.8 GB in the same runs).
- send memory (send.rs:213): 5 allocations 1,080 MB, 1,077 in memory. Launchers set VICTORY_FIRST_SEND_AHEAD=1 with VICTORY_FIRST_SEND_MB=1024: one 1 GiB buffer made and every page written at load, kept until 120 s after the last send over 48 MB [code]. A frame sends 16 to 25 MB [seen].
- list scratch and uploads (mod.rs:407): 100 allocations 749 MB (400 in memory); host.rs:2249 610 MB (380); shadow.rs:7960 545 MB (545); texture staging texture.rs:2838 145 MB (70); host.rs:2199 137 MB (96); host.rs:10550 120 MB (120); gather.rs:215 109 MB (61).

**Who is not ours to shrink** (other branch): title heaps 1.6 GB, title page views 3.6 GB in memory.

Ranking and cuts: see the next lines of this section as they are built.

**Budget (owner goal: no paging on a 32 GB PC).** A 32 GB PC has about 31.9 GB usable. Windows, a browser and a chat program take 6 to 8 GB in use (the player's PC: 27.7 of 31.9 GB with the game; this PC at rest: 12.2 GB committed before the game). Windows pages when available (free plus standby) falls under about 2 GB, and the standby list is what keeps the title's files warm, so the number used here is: **working set of the game at most 16 GB and commit at most 18 GB**, which leaves 4 GB or more free beside 8 GB of other programs. Today: working set 17.6 to 19.8 GB, commit 19.4 to 21.4 GB [seen], so the gap to close is 2 to 4 GB of working set. A cut counts toward it only when it removes pages (a smaller allocation, one never touched); a page trimmed from the working set that the game reads again is paging and does not count.

**Corrected budget (owner, 16 GB PC: no paging).** Windows and services take 3.5 to 4 GB of 16, so the whole process must fit in about 11 GB in use, and its commit in the commit limit (16 GB plus the default pagefile, about 19 to 20 GB) with Windows' own 4 GB beside it: about 15 GB of commit. Today 18 to 20 GB in use and 19.4 to 21.4 GB commit [seen]: 8 to 9 GB of memory and 5 to 6 GB of commit to remove. The commit is the harder limit: the driver charges commit for every byte it puts in the card's memory (probe, 30/11), so 8 GB of VRAM in use is 8 GB of commit however little of it is in RAM [seen in the memory map: 10.8 GB write-combined committed, 5.5 GB in memory]. The launcher says 24 GB as the line under which it warns, with the real numbers (19 GB of memory, 21 GB of commit).

**Ranking toward 11 GB in use / 15 GB commit, our memory only (GB of memory in use; commit in brackets). [seen] number from the map, [code] read, [inf] inferred, "measure" a run names it.**

| # | Block | Now | Question from scratch | Cut | Verdict |
|---|---|---|---|---|---|
| 1 | Card-visible host copies of title memory (shadow.rs:778) | 2.9 (3.0) | Must the bytes live in PC RAM? Only the CPU's compare and landing read them; the card reads them over the bus. A copy in card memory takes 0 of RAM but 3.1 GB of the card, which is full (8.7 of 11 GB, textures wait). | 2.9 only if the card can give 3.1 GB: not without a smaller picture | measure first: how many of the 3,495 copies the CPU reads after the first send (the `copied from` lines of copystat list them); the ones it never reads (card-only) can be card-resident and cost no RAM |
| 2 | Driver's 1 GiB reservations (pipelines, list memory) | 1.7 (1.7) | 17,561 translations, pipelines are made and never let go; 0.16 MB each in the reservations (probe) | up to 1.0 by letting go pipelines idle for minutes (the library on disk remakes them) | measure: pipelines alive and idle seconds; a re-make is a hitch, so only idle over 5 min |
| 3 | Send memory (send.rs:213), 1 GiB made ahead and written | 1.1 (1.1) | A frame sends 16 to 25 MB; the ahead memory only avoids first-send faults | 0.75 for 2 min after each large send; spare cap 768 to 256 saves up to 0.5 | built: `VICTORY_FIRST_SEND_LEAN`, `VICTORY_SEND_KEEP_MB`, off, counter "send memory" |
| 4 | Process heap segments | 1.65 (1.7) | 665 MB in 58 blocks of 1 MiB and more, not traced (251.6, 82, 61, 48) | unknown, 0.3 to 0.6 | measure: a heap census by call site (not built) |
| 5 | List scratch, uploads, shared CPU sides (mod.rs:407, host.rs:2249/2199/10550, shadow.rs:7960, gather.rs, texture staging) | 1.3 (2.1) | Upload memory is write-combined and written once per use; sized by the largest list ever, kept | 0.4 to 0.6 with caps by use (high-water per minute) | measure: high-water bytes in use against bytes held, per maker (the map has makers) |
| 6 | Title heap snapshot, CPU 174 MB and card-visible 174 MB | 0.35 (0.35) | The CPU snapshot is for compares; the card twin for reads | 0.17 if one is dropped | the AGENTS 'one move per byte' rule; measure who reads the CPU one |
| 7 | Driver and pipeline library files (mapped, clean) | 2.5 in the working set (4.9) | Clean file pages: Windows drops them without the pagefile | 0 paging cost; not a commit item | leave |
| 8 | Commit of the card's mirror (write-combined 32 and 64 MiB blocks) | 0 of RAM (5.3 commit) | The driver charges commit per byte of card memory | only a smaller card footprint (textures, targets) | not ours |

Sum of what is cuttable by our code with the evidence in hand: 1.2 to 1.6 GB (rows 3 to 6 and the safe part of 2), against 8 to 9 needed. The rest is rows 1 and 8, which need the card's memory or the title's, and the title's own 5.2 GB (heaps 1.6 + page views 3.6, claude/ram-title). A 16 GB PC with no paging is not reachable by trimming ours; it needs row 1 moved to the card for copies the CPU never reads, and the title's side lazily backed. Measure before building either.

**Correction (3/12, claude/ram-32): the card-mapped blocks are not in RAM.** The map's "card, mapped (block)" allocations (shadow.rs:778, 3.0 GB, "in memory" 2.9 GB) are D3D12_HEAP_TYPE_GPU_UPLOAD blocks (resizable BAR, card memory the CPU maps). The walk's "in memory" bit is the page table's valid bit, which is also set for BAR pages. Proof from the same run (memcen3-1203-0631) [seen]: private working set by the counter is 9.64 GB, while the walk's private "in memory" sums to 12.5 GB; the 2.9 GB difference is exactly the BAR blocks. So of the 5.5 GB "write-combined in memory", about 2.9 GB is card memory, and it costs commit (3.0 GB, the driver's charge) and card memory, not RAM. Private RAM is 9.6 GB: title heaps 1.6, process heap 1.65, write-combined that is really in RAM about 2.2 (send memory 1.08, uploads and scratch), other private 3.7 (1 GiB driver reservations 1.7). Mapped working set is 9.9 GB: title page views 3.6, mapped files and views at host addresses 5.5, libraries 0.26; views of the same pages at two addresses count twice in the working set, so the physical total is lower than 19.5 GB by an amount not known yet. The earlier ranking row 1 ("2.9 GB card-visible copies in RAM") is therefore wrong for RAM; it stands for commit and card memory.

## claude/ram-title: the title's own memory as we host it (3/12, ledger built, not run in the game)

Marks: [seen] in a log of this tree, [code] read in the code, [probe] measured with a small program on this PC, [inf] inferred.

Budget (owner, 3/12): no paging on a 16 GB PC. Windows takes 3.5 to 4 GB, so the whole process fits in about 11 GB in use, and its commit fits in RAM plus the default paging file. Today: 18.7 to 19.8 GB working set, 9.1 to 10.5 GB private, 20.3 to 21.4 GB commit [seen lm0, uswide, cfo1 mem.txt]. To remove: 8 to 9 GB in use. The title's share of it is the smaller part (below); the rest is ours (claude/ram-32).

**Where the title's bytes are** [seen memcen3-1203-0631 and co2-ab3-1202-2034, diagnostics builds, committed / resident; resident is one page in sixteen asked of the working set]:

| Block | Committed | Resident | Notes |
|---|---|---|---|
| the title's heaps (private, console addresses) | 3.07 GB | 1.6 GB | 1.4 GB commit charge that is not resident: untouched or sent to the pagefile |
| views of the title's pages (mapped, console addresses) | 9.1 GB | 3.6 GB | pagefile-backed sections, committed when first mapped or written (code) |
| mapped at host addresses (our whole-section windows, driver cache, pipeline library) | 9.9 to 10.4 GB | 5.5 to 5.7 GB | the windows show the same physical pages as the title's views, so the working set counts them twice [inf] |

So the title's unique pages are somewhere between 5.5 and 9 GB committed and 3.6 to 5.7 GB resident; its heaps another 1.6 GB resident. The commit total (20 GB) is the private 9 to 10 GB plus about 10 GB of sections [inf, matches the sum]. The working set (19.8 GB) overstates RAM by the double-counted section pages; the task manager's "in use" is lower, but the player's 87 % is real.

**What cannot be given back** [probe, PowerShell P/Invoke, 256 MB to 1 GB section made the way `make_section` makes it]: `VirtualFree(MEM_DECOMMIT)` on a view of a reserved pagefile section fails (error 87), at 64 KiB and at 128 MB; `VirtualAlloc(MEM_RESET)` on it returns the address and changes nothing (working set and free memory the same, content kept); `DiscardVirtualMemory` fails (158). A page of a section goes only when the section does (every view unmapped, handle closed). So there is no "decommit what the title freed" for the page pool; the lever is the size of the sections (`VICTORY_SECTION_MB`, 16 in the launcher today) and whether the title frees whole chunks. For the title's private heaps the real calls already pass through (decommit and reset work there).

**The title asks nothing of the figures we give it**: `XMemGetWorkingSetStatistics` was never asked in the diagnostics logs (0 lines in memcen3, co2-ab3, wide1), the adapter's memory sizes are the console's and the title sizes by device type [code, `console.rs`]. So no pool of the title shrinks by telling it a smaller budget; the Series S type would, but it changes the assets (the picture), which is out of bounds.

**Ranking toward the 8 to 9 GB** (title side only; GB are resident unless said; verdicts by the rule "refute first"):

1. PC copy of GPU-only data in the page pool (textures streamed by DirectStorage, 2.1 GB alive on the card as host textures [seen memcen3], PC pages the same size or more) [inf]: up to 2 to 3 GB. Not buildable now: pages of a section cannot be dropped (probe), and the title may still read or partly rewrite them (the census says the title reads the page pool: 3.9 MB landed a frame). Needs (a) the ledger's numbers, (b) a proof that no title CPU read touches texture pages after the upload (static, with the decompiler; or a guard-fault probe in a diagnostics run), (c) a way to free: pages of such textures in sections of their own (a texture's pages in small sections the title's allocator unmaps). Measure first.
2. Pages the title owns but shows in no view (committed, not mapped now) and pages it freed that sections still hold: the ledger prints both, and what 1, 4 and 16 MiB sections would give back of each. Prediction: small for freed (the title frees few), unknown for idle. Run decides; the switch to cut is `VICTORY_SECTION_MB` (exists) plus, for idle pages, a release rule that the title's allocator semantics must allow (a title that unmaps a page and maps it back later expects the bytes). Measure first.
3. Commit not resident: 1.4 GB in the heaps and an unknown part of the 9 to 10 GB sections (commit is charged when a view is mapped, `commit_shown`, the whole view, not the touched pages). Lazy commit by a fault handler would cut commit by up to 4 to 5 GB [inf] and RAM by nothing; costs a fault (13 us) a first touch and a risk with every reader of ours that goes through title memory (`read_into`, the write watch, landing). No: RAM is the goal, commit stays inside RAM plus the default paging file (24 GB on this PC; the launcher checks it).
4. Whole-section windows (host views over all committed pages, 5.5 GB in the working set): no RAM, only the working-set figure. Skip.
5. DirectStorage staging: bounded at 256 MiB, buffers freed after a request [code]. Not a block.

Not title side but the biggest of the 8 to 9 GB, for the owner's picture: write-combined blocks 5.5 GB resident of 10.8 committed, process heap 1.7, command allocators 1.7 (three 1 GiB reservations), shadow copies of title memory 2.8 GB alive (windows outside buffers 2.0) [seen memcen3]: these are claude/ram-32's.

**Built (off): `VICTORY_RAM_LEDGER=1`** (`victory-hle/src/modules/xmem/ledger.rs`; release builds too, no diagnostics feature): from 60 s after the title's first physical pages, ten times, 30 s apart: the process and the PC (working set, commit, free, commit left); the title's physical pages (sections, reserved, committed, owned, shown by a view, owned and shown nowhere, freed and held, and what 1, 4 and 16 MiB sections would give back); the address space by eight classes with committed and resident (the files told from pagefile-backed mappings), and the title's private allocations with the most committed memory that is not resident. It changes nothing. **The one run needed**: a capture of the street save, PGO release, `VICTORY_RAM_LEDGER=1`, 5 minutes (so the ledger prints about eight times); read the "ram ledger" lines. With them the cuts of 1 and 2 are sized and chosen; before that a switch would be a guess.

**Launcher check** (`scripts/setup.ps1`, step 8b): warns, before play, when the PC has under 20 GB of RAM or under 24 GB of RAM plus paging file, in plain words; the figures are the measured ones and move down as cuts land.

**Built 3/12 (claude/ram-32): `VICTORY_MEM_CENSUS=1` (off, read once; release-like `quick --features ab` build; changes no behaviour), merged with the title's `VICTORY_RAM_LEDGER=1`.** One 5-minute street run answers the open rows (lines "memory census, ..." of target `victory_gpu::memcensus`, once a second except the walk, every 60 s on a thread of its own, about 0.5 s):
- Row 1 and 6: "host copies by kind" (two-sided, BAR window, window, buffer, in place: copies and MB; read by the CPU ever, after 30 s of life, never read and over 30 s old), "host copies whose CPU side a site read" (12 sites of `shadow.rs`: verify, snapshots, copy back, compares, landing), "host copies of 64 MiB and more" (each with the sites that read it: the 174 MB heap) and "CPU reads of host copies' CPU sides per frame" by site, with the share in copies of 64 MiB and more.
- Row 2: "host pipelines idle": alive, unbound for over 60, 300 and 900 s, and the 1 GiB private reservations' committed and valid MB at the last walk, with MB valid a pipeline.
- Row 4: "large heap allocations by stack" (every live allocation of 1 MiB and more of the global allocator, by the first four return addresses as `victory.exe+RVA`, resolved with the run's PDB). The old "heap: mimalloc holds" line actually uses `mi_process_info`: its resident, committed and peak bytes describe the process, not allocator retention. Its label is corrected on 4/12. The release heap is mimalloc, not the system heap the diagnostics map measured.
- Row 5: the send memory's peak out with submissions against what is held ("send memory" line), and per maker (upload, shared, card mapped, pool, with file:line) the allocations and committed MB in "address space walk, by holder", with the buffers and bytes made.
- The write-combined commit: "address space walk, by holder" lists every allocation group with committed and valid MB: ours by maker and heap kind (a "card, mapped" holder is card memory through the BAR, not RAM), "write-combined, no maker" (the driver's, by block size), mapped files by name, the title's views, the 1 GiB reservations.

## claude/ram-cuts: the reading of ramfull2-1203-1502 (census plus ledger, 5 min, street), and the cuts it supports (3/12)

Marks: [seen] in the log, [inf] inferred. Run: working set 19.1 GB, commit 20.8 GB, private working set 9.75 GB, card 8.31 GB, shared 2.49 GB, 0 WARN.

- **The working set overstates the RAM.** [seen] The ledger counts a page once per view: title views 20.2 GB committed, 10.1 GB resident, while the title owns 294 sections of 4.4 GB (4,412 MB committed, all shown by a view, 0 freed and held). [seen] Private "valid" by the ledger sums to 11.96 GB (10.07 title private + 0.02 + 1.87 reservations) against 9.75 GB private working set: the 2.2 GB gap is the BAR windows (4,322 copies, 2,286 MB). **Correction, 4/12:** the former 12.2 GB physical-RAM estimate subtracted that BAR gap a second time from private working set and is withdrawn. Dividing valid pages by `ShareCount` also does not deduplicate aliases: that field counts sharing processes, capped at seven. Neither calculation establishes unique physical RAM or the gap to the target. See "Warning corrections (4/12)" below.
- **Walk labels were wrong in this build.** [seen] Host allocations lie below 1 TB here, so "title private (console addresses) 17.4 GB committed, 10.1 GB valid" holds our upload, scratch, BAR and pool blocks too. Fixed in `memcensus.rs`: makers first, then write-combined, then the 1 GiB reservations, then "private, no maker (title heaps or untracked)" by size class.
- **Host copies** [seen]: BAR windows 4,322 copies 2,286 MB, none read by the CPU ever (3,616 copies, 1,645 MB over 30 s old): card memory and commit, not RAM. Two-sided copies 3,534, CPU side 687 MB; the only site that ever reads a CPU side is "landing, merge" (2,314 copies, 575 MB, 448 reads and 19.3 MB a frame, 0.89 MB of it in the 174 MB copy). Never read and over 30 s old: 1,189 two-sided copies, 111 MB. Verdict: dropping CPU sides is worth at most 0.1 GB: rejected.
- **Pipelines** [seen]: 3,466 host pipelines alive, 1,749 unbound over 60 s, 1,654 over 300 s, 0 over 900 s; the 1 GiB reservations hold 2.0 GB committed, 1.88 GB valid: 0.54 MB per pipeline. Releasing the 1,654 idle ones would give back up to 0.9 GB if the driver returns it (not proved). Rejected for now: a pipeline idle for 5 minutes comes back with a scene change, and a draw whose pipeline is being made again is dropped, which is a hole in the picture.
- **Heap** [seen]: allocations of 1 MiB and more are 692 MB in 185 live blocks (251 MB in one, 82 MB in one, 112 of 1 MB, 67 MB in 12); not the 1.65 GB of the diagnostics map (that was the system heap; the release heap is mimalloc). The "heap" line's mimalloc numbers are the process's (resident 16.8 GB, commit 19.8 GB), not the allocator's own: not used.
- **Send memory** [seen]: with `FIRST_SEND_LEAN=1 SEND_KEEP_MB=256` the send uploads are 9 allocations, 410 MB made, spare held 96 MB, 0.00 made new a frame: against 1.08 GB resident in memcen3: **about 0.7 GB less RAM, no cost seen**. The counters of the line were wrong (the not-made-ahead MB added once a frame, the in-flight peak wrapped); fixed.
- **Built, on by default in the launchers** (`apps/victory/src/play.rs`, `Play-VIctory.cmd`; env overrides): `VICTORY_FIRST_SEND_LEAN=1`, `VICTORY_SEND_KEEP_MB=256`. Counted: 0.7 GB.
- **Title side** (ledger) [seen]: the title's private allocations hold 7.3 GB committed and not resident (six largest gaps 1,277 / 1,162 / 951 / 998 / 281 / 194 MB, resident 535 / 825 / 636 / 872 / 92 / 0): commit, not RAM. A lazy commit would take it off the commit and none off the RAM; not built.

## claude/mem-commit: the owner's play log of 3/12 against the memory ledger (4/12, read from logs and code; no run)

Marks: [seen] in a log, [code] read in code, [inf] inferred. Logs: the owner's play session (release PGO, 14 min, user-1203-2151) and ramfull2-1203-1502 (census and ledger, same build family).

- **Memory did not cause the freezes of the session.** [seen] 37 freezes ("freeze over"), all 37 name "waiting for a host pipeline (the frame's budget)" in the list threads; none names a page fault or a copy. Over the 37 the whole PC read 91,409 pages from disk (357 MB, largest 18,567 in one freeze) and our process took 1,082 hard faults. The PC itself was at its limit: system commit 40.9 to 47.0 of 48.9 GiB and 0.6 to 3.2 GiB of RAM free in the freeze lines. The game's part in that commit is 20.1 GB private (ledger, ramfull2) plus 4.4 GB of title sections; the rest was other programs. So the front for freezes is the pipeline wait, not RAM.
- **Not holders** [seen, ledger "host mapped, files" 7 MB committed, 1 MB resident; "host mapped, pagefile-backed" 4 MB]: the pipeline library's file maps and the driver's DXCache files hold no memory now. The 1.9 GB of 1 GiB private reservations (3 allocations, 2,034 MB committed, 1,876 valid) is the driver's: pipelines and command allocator memory. [seen, memcen runs] 92 to 95 allocators made, and private bytes grew 0.6 to 1.1 GB while lists were made, at most 1,002 lists alive.
- **The title's private commit is the title's own ask** [code, xmem.rs:141-300 passes the title's `MEM_COMMIT` through unchanged; reservations are `MEM_RESERVE` only]. 7.3 GB of it is committed and not resident (six regions: 1,277 / 1,162 / 951 / 998 / 281 / 194 MB; the 194 MB one has 0 resident). Nothing of ours rounds it up. Giving it back means committing lazily on a fault, which costs commit nowhere else and RAM nothing (see ram-title, 3); not built.
- **Copies that outlive their use, counted** [seen ramfull2]: BAR windows 4,322 copies 2,286 MB (commit and card, no RAM), none read by the CPU; two-sided CPU sides 687 MB, read only by the landing merge (19.3 MB a frame). The CPU sides never read and over 30 s old are 111 MB: the largest cut by our code that keeps rule 3 is 0.1 GB, as claude/ram-cuts said. No byte is moved twice that a cheaper owner could move once.
- **Left to a run, not to code**: the walk labels of ramfull2 lump our blocks with the title's heaps (fixed in memcensus.rs since, no run after it), so "title private 17.3 GB committed / 10 GB resident" cannot be split into the title's and ours from that log. One 5-minute street run with `VICTORY_MEM_CENSUS=1 VICTORY_RAM_LEDGER=1` on the current build splits it, and then the 7.3 GB gap can be assigned.

## LEGACY_MUL_PLAIN by class, and the watch (3/12, claude/card-shaders, replay only)

`VICTORY_LEGACY_MUL_PLAIN` is now a policy: `1`/`all`, or a list of `ps`, `vs`, `ms`, `cs`, `gs` (merged stages), `cs-tex` (compute programs with no store but image stores); `VICTORY_LEGACY_MUL_KEEP=<16-hex hashes, comma>` keeps the guard in those programs. All in the translation key. Replay of capture-2 (card ms, median of 13 to 17, retranslated both arms, blake3 218f02ad8118fab4 in every arm): `ps` 16.21 -> 16.22 (0.0), `vs` 16.06 -> 16.09 (0.0), `ms` 16.27 -> 16.03 (-0.24), `cs` 16.35 -> 15.64 and 16.01 -> 15.26 (-0.71, -0.75), all stages about -0.9. Pixel and vertex programs carry nothing: the gain is compute and mesh, the programs that decide what exists. By program (compute, top 80 by time): 776d lighting 0.67 -> 0.52, e71c 0.21 -> 0.16, c4183d3c 0.45 -> 0.43; of the 0.35 ms listed, 0.31 sits in programs that store only to images. `cs-tex` changes 318 of the 1,254 programs: capture-2 18.24 -> 17.68 and, arms swapped, 18.48 against 18.30 (a noisy session: -0.56, then +0.18); capture-3 (21 loops) 19.19 -> 18.67 (-0.52), blake3 58c417dc0a39a5dc in both. Predicted gain left with the guard kept in mesh, vertex, pixel and every compute program that stores to buffers or memory: about 0.4 ms.
- Watch (diagnostics builds, `VICTORY_LEGACY_MUL_WATCH=1`, `=2` also counts a -0 made +0): each guarded multiply adds 1 atomically to a dword in the tail of the faults buffer (counter = low 12 bits of the program's hash) when the guard turned a NaN into 0; the memory part logs every 10 s `legacy multiply watch: the guard changed a result` with kind, index, hits and the hashes sharing the counter. Checked offline only: `victory translate --validate` of the 1,254 containers of capture-2 with the watch on: 1,253 validated; the one error (a mesh program's TEXCOORD interpolation) is not from the watch. The replay cannot run it (its root signatures are the recorded ones: 921 pipelines refused with the swapped shaders). Not run live.

- Watch fix (3/12): run watch1-1203-1511 lost the device 60 s in (0x887A0006) with no watch line logged. Two causes read from the code: (1) draw.rs bound the faults root UAV only when the program has the title-memory slot (`memory` is Some), and the watch gave the slot to every program with a guarded multiply: a hit wrote through an unset root UAV; (2) the counters were atomic adds into a buffer in the PC's memory (custom L0 heap), where only plain stores were ever used. Fixed: programs with the slot and no title memory are bound to a stand-in buffer of the same layout (`memory::watch_only_buffer`), the shader stores a 1 (no atomics), the layer reads and clears the flags every 10 s. Not run live.

## 3/12 evening: live checks of the legacy-multiply guard and two players' reports

- watch1-1203-1511 (`VICTORY_LEGACY_MUL_WATCH=1`, first form: atomic counters in the fault buffer, the root fault UAV given to every guarded program): the host device was removed at 60 s (0x887A0006). Cause read from the code (not separated by the dump): a root UAV left unbound in programs that read no title memory, or atomics in the PC-memory fault buffer. Fixed in 3014750b (plain stores of a flag, a spare buffer bound where the slot had none).
- watch2-1203-1518 (fixed form): no device removal; in 150 s one line, `kind=0 index="cc1"`, three programs sharing the counter slot: 8638dcc1dbfc8e84, b6e54cc19f138875, 95988cc1e16f1d89 (hashes of translated programs; the guard turned a NaN into 0 there). Then the title wrote to 0x0 at 152 s (crash-7368; the run was cold, new cache key, frames standing before it). Not yet explained: no run of the watch or of `PLAIN=cs-tex` until it is.
- Per stage in replay (capture-2, picture identical): plain multiply in pixel and vertex programs saves 0.0 ms, in mesh 0.24, in compute 0.7; compute that writes only images (`cs-tex`, 318 of 1,254 programs) 0.56 and 0.52 on capture-2 and capture-3, about 0.4 expected live.
- A player of the public release (Ryzen 7 5700X3D, 32 GB DDR4-3200, RTX card, about 20 fps): commit at 49.4 of 50.3 GiB, thousands of pages read from disk a second, frames of 300 to 600 ms; and his title.toml lacks the r2.* facts, so `VICTORY_NATIVE_R2=2` did nothing (the INFO "range of R2 not known" every second). Since 30975793 the layer warns once per default-on feature whose facts are missing (`E-TITLE-FACTS-MISSING`, list in scripts/title-facts.txt) and the launcher says so before playing.
- ramfull2-1203-1502 (main 30975793, census and ledger on): working set 19.1 GB and commit 20.8 GB; the address walk includes aliases and BAR windows. **Correction, 4/12:** the former estimate of about 12 GB unique physical RAM is withdrawn for double subtraction of BAR. The 7.3 GB committed but nonresident in the low-address private band is not proven title ownership or never-touched memory. Details and attribution limits in "claude/ram-cuts" above and "Warning corrections (4/12)" below.



## cs-tex rejected: image-only compute decides visibility (ct1/ct0-1203, 3/12, claude/card-shaders)

Two video runs of the same exe (quick build, no diagnostics, preloaded), street save. ct1-1203-1525 with `VICTORY_LEGACY_MUL_PLAIN=cs-tex` and `VICTORY_LEGACY_MUL_KEEP` of the three programs the watch named (8638dcc1dbfc8e84, b6e54cc19f138875, 95988cc1e16f1d89): pop-0.png at 50.9 s has the palms and bushes gone for a frame, the same fault as mp1; absent.py: ferns absent 2, pot plants absent 29 times (13 runs, the longest 4 frames). ct0-1203-1528, the base: its one pop is camera motion, ferns 0, pot plants 0. So a compute program that stores only to images is not outside what decides visibility: a hi-Z or occlusion pyramid is image-only compute, and a NaN where the console has 0 in it takes whole meshes out of the next frame's culling. The class split by stage or by what a program stores does not separate the programs that need the guard from those that do not, and the watch cannot (one run, 150 s, three programs on one counter). Replay numbers that predicted the gain (all pictures byte-equal in the replay, which never held the failing frames): pixel and vertex programs 0.0 ms, mesh -0.24, compute -0.7, of which image-only compute about -0.4 (capture-2 -0.56 and +0.18 in two paired runs, capture-3 -0.52). Nothing left predicts more than the 0.3 ms bar with a safe picture; no other class is built. The switches stay in the tree, off: `VICTORY_LEGACY_MUL_PLAIN` (`1`, a stage list or `cs-tex`), `VICTORY_LEGACY_MUL_KEEP`, `VICTORY_LEGACY_MUL_WATCH` (diagnostics).

## The list threads at 94 ms of CPU: what the profile names, and one switch (4/12, claude/list-cpu2; analysis of uswide-1203-1334, no run)

The profile (ustack, six list threads, 9,238 running samples of 14,324; a share of the running samples times 94.1 ms of CPU a frame, burnq) after `CARD_FILL_ONCE` was not yet on. Inclusive, ms of CPU a frame: `State::tables` 65 % (61 ms; its self time 12.1 %, 11.4 ms, mostly the inlined per-slot lookups of `make_listed_with`), `ListViews::build` 12.9 % (12.1 ms, 7 ms of it the driver's view creation), `readable` 12.5 % (11.8), `card_fill_at` 8.3 % (7.8, before FILL_ONCE), `shadow::lookup` 6.6 % (6.2), the slot and resource mutexes 8.1 % self (7.6; `keep_swap` of `constant_made_with` 2.1 %, of `listed_write` 1.1 %), `close_bookkeeping` 4.0 % (3.8), `root_srv_table` 4.2 % (3.9). Driver frames (OpenAdapter10, NVAPI_Thunk, the layered device) are 26 % of the samples (24 ms), mostly cold memory, not call counts (tried.md).

The title writes its records to new slots and its views to the per-frame pools: 78 % of the views of a frame are new, so no key of the slot, the words or the content carries over (tried.md, claude/list-pole). What repeats inside a list is memoized already (`ready_once`, `TABLE_ENTRY_ONCE`, `READY_VIEWS`, the list's views, `CARD_FILL_ONCE`).

One site is left that costs per constant buffer and is not memoized: the slot of a card-filled constant owns the chunk (a lock, a reference, and the same again when the next table takes the slot). `VICTORY_CARD_HELD=1` makes it not own it; model in tried.md (3 to 3.5 ms of list CPU, 0.15 to 0.2 ms of p95). Everything else the profile shows is under 1.5 ms of CPU a site (tried.md, rejected on paper with the arithmetic). The sum of what is named is under 10 ms of the 28 ms the task wanted.

The run: `VICTORY_AB=1.2r,VICTORY_CARD_HELD,VICTORY_TWIN_COPY,VICTORY_TABLE_PREFETCH,VICTORY_LIGHT_LOCKS` on a quick `ab` build of this branch (each switch an arm against the base, 150 s, 73 pairs as cl3 did).

## `TABLES_INPLACE` + `CB_ALIGN256=2` on `NATIVE_R2=2` (`ti2-1203-1559`, 3/12): worse, parked

Quick `ab` build, `VICTORY_CB_ALIGN256=2`, `VICTORY_AB=1.2r,VICTORY_TABLES_INPLACE`, 150 s, 73 pairs, street save (level 20.1 ms, p95 24.3, CPU 246.0 ms):
- `p50 +1.40 ± 0.10 ms`, `mean +1.28 ± 0.10`, `p95 +0.46 ± 0.15`, `cpu +12.08 ± 1.00`, `list +7.17 ± 0.36`, `submit +0.52 ± 0.06`, `ours +3.67 ± 0.13`.
- Census from `ti2`: 5,461 tables kept in place, 11,849 made afresh (7,141 past the host heap's 500,000 slots — the 8 MiB gap lies in slots 300k–650k; 2,008 unnamed; 2,699 CBV refused, 2,593 off 256 bytes because 68 % of CBVs come from a second allocator at `+0x4da8f63`); `card_fill` lists fell 89.9 -> 66.6. Even with the kept tables, mirroring directly into the shader-visible WC heap and running `constants_inplace` before fallback cost +7.17 ms of list CPU and +3.67 ms of `ours`, and `cbv_made` captured stack traces on every 8th CBV while the switch was on. Stays off.

## `VICTORY_PLACED_NO_BAR_READ` and `VICTORY_PLACE_COPY_TRANSITION_ONLY` (`pnb1-1203-1609`, 3/12)

Profile `uswide-1203-1334` (`u-submit.txt`) showed `native_r2::stream_read` at 5.9 % of `victory-submit`, 81 % of it from `place.rs` (`Placed::prepare`, 19–20 calls / 0.16 MB a frame) reading `native_r2` VRAM over the BAR for copies that already ran on the card and declared `p.dst` via `to.gpu_writes`. Built `VICTORY_PLACED_NO_BAR_READ=1` (off by default, live with `VICTORY_AB`; `Placed::on_card_source` in `host/place.rs`, read in `host.rs`).

Factorial in-run A/B `pnb1-1203-1609` (quick `ab`, 150 s, 72 pairs, level 18.7 ms, p95 24.2, CPU 240.5 ms, 0 crashes, 0 new warnings):
- `VICTORY_PLACED_NO_BAR_READ`: `p50 -0.12 ± 0.15`, `mean -0.16 ± 0.15`, `p95 -0.33 ± 0.18`, `cpu -2.41 ± 0.89 (-2.7σ)`, `list -0.52 ± 0.41`, `submit -0.08 ± 0.06`, `ours -0.21 ± 0.09 (-2.4σ)`. `place.rs` BAR reads dropped from 19.3 calls / 0.156 MB to ~0. On by default in the launchers (`apps/victory/play-defaults.txt`).
- `VICTORY_PLACE_COPY_TRANSITION_ONLY`: `p50 +0.05 ± 0.15`, `p95 +0.38 ± 0.18`, `cpu +0.53 ± 0.89`. Stays off.

## The stack of 3/12 evening (st5-1203, in-run A/B, main 503cdf47 quick+ab, 150 s, 73 pairs, level 19.6 / p95 23.3)

(st4 before it named every switch twice, VICTORY_VICTORY_..., so nothing was switched: its table is noise and is not used.)

| switch | p50 | p95 | list CPU |
|---|---|---|---|
| CARD_HELD | -0.15 +-0.09 | -0.13 +-0.14 | -1.35 +-0.33 |
| TABLE_PREFETCH | -0.06 | -0.10 | -0.34 |
| TWIN_COPY | +0.02 | +0.33 +-0.14 | -0.92 |
| LIGHT_LOCKS | +0.05 | -0.20 | 0.0 |
| ASYNC_RANGES | +0.09 | -0.11 | +0.30 |
| ASYNC_COMPUTE | +0.27 +-0.09 | +0.49 +-0.14 | -0.56 |

CARD_HELD goes on in the launcher (picture ch1-1203-1550: 0 pops in 2,713 frames, ferns absent 0; the pot's absence count, 28, is the same as base runs' 24 to 56 with the camera there, so it is not a measure of this switch). ASYNC_COMPUTE stays off (worse, as before); TWIN_COPY stays off (p95 worse); the rest within the noise, off.

## The copy-back by copy, and what the 7.7 ms "copying back" is, 3/12 (claude/readback-cut; read from fl6-1203-1203-0213 and the origin census nm-origin2, nothing run)

- The frame line's "copying back" is the relay's landing up to "ranges done with", not a memcpy of 3.3 MB. In fl6 (47.6 fps, 21.0 ms) it is 7.7 ms a frame, and the landing line splits it: which pieces to fetch 1.00, the fetches 2.8 (waits of the relay for the copy of 14.8 MB over the bus and for the card to reach it), merging what was fetched 3.63 wall (9.73 ms on 4 threads, 56 jobs; 1.54 of the thread time opening or noting guards), ranges done 0.20. The "read-backs and lists" 3.93 ms are after it and not in the 7.7. The relay is 11.8 ms a frame landing in all and waits 8.5 more for the card with nothing to land.
- Bytes: 11,290 pieces compared a frame, 382 flagged and fetched (14.8 MB), of which 3,748 pages of 4 KiB, 1,973 with a new byte (7.7 MB), and 3.3 MB put into title memory (3.18 MB as dwords). So the bus and the merge read 14.8 MB to put 3.3. A compare that flags 4 KiB pages instead of 64 KiB pieces would fetch about half (a change of our compare pass; not built).
- Origin census of 2/12 (nm-origin2, the street, lazy landing on): fetched/landed MB a frame: page pool (mapped, 1.7 GB, 26,118 regions) 9.32/3.08, 1.3 GB private region 2.53/0.16, R4 1.32/0.08, R3 1.18/0.06, 1.2 GB region 0.22/0.05. 90 % of what is put into title memory is the pool; it is mapped memory.
- What `crate::lazy` already leaves on the card: tun-sw1-1202-1608: 25.5 MB held, 32 to 35 MB a frame not fetched, 0.00 faults (no CPU touch landed anything). It holds a piece only if the whole copy is one private, committed read-write region (`lazy::private`), so the pool (mapped, and aliased: one physical page may have several title addresses, so a no-access view of one of them proves nothing about reads through the others) and the 174 MB heap (five views) are never held. That is why 14.8 MB is still fetched.
- Which copies the title's CPU reads is not proven by anything in the tree: the write watch sees no reads, and R3/R4/pool have no reader proof (memclass-writers.md, native-mem-design.md section 6). The proof that exists is a fault: a piece left on the card is no-access, so any CPU access to it, read or write, faults. Built (not run): `VICTORY_LAND_ONLY_READ=1` (off; `VICTORY_AB` live). A touch lands the piece it hit alone (`lazy::Scope::Only`) and bans that piece (64 KiB cell) from being left again; the other pieces of the copy stay on the card. Before, one touch landed every piece of the copy and ended the copy's leaving for good. Rule 2 holds as before: the fault lands the card's bytes before the access goes on, and the next landing's merge reads title memory only through the guards' rules unchanged; rule 1 and 3 are not touched (the compare, the sends and the refresh cut are the old ones, per run). Cost: one stall of the touching thread (a card round trip) per piece touched, once.
- `VICTORY_LAND_CENSUS=1` (diagnostics build; off) adds a line per period: `copy-back census per frame` with totals (MB fetched, MB new bytes put, MB left on the card, faults that landed a piece, reads and writes by the fault record) and the 12 copies that fetched most: title address and size, kind of memory (private, mapped, image, write-combined), MB fetched and put, and where the changed pieces went (left now, stays, touched, read before, cold, not private, overlap, placed, unfit, changed). That is the census of which copies are read back, by copy and by reason, and the read-versus-write split of the touches that decide what the title's CPU reads.
- Not done, with the reason: no skipping of the landing of the pool (mapped, aliased) or the heap copy: no proof of a reader and no way to detect a read there that is sound with aliases. No change of the merge (`safecopy::merge` already reads title memory only where the card's bytes differ, 32 bytes at a time, on 4 threads; a streaming-load version would be a guess until a profile of the 8 ms of thread time says where it goes). The existing test `lazy::tests::what_is_left_on_the_card_counts_as_written` fails on the base too (write watch reports no pages in this build and PC).
- Gates: build quick ab, clippy -D warnings (default features and diagnostics) on victory-gpu, tests `lazy` (7 of 8; the failure above is of the base) and `land` (7 passed), policy. Not run: the game, and a replay does not exercise the landing.

## `VICTORY_LAND_ONLY_READ`, `VICTORY_REFRESH_SKIP_R2`, `VICTORY_READY_UAV`, and `VICTORY_CBUF_ROW_CACHE` (3/12)

- **`rc1-1203-1628` (`VICTORY_LAND_ONLY_READ=1`, 72 pairs, quick ab):** `p50 +0.00 ± 0.09`, `mean -0.12 ± 0.09`, `p95 -0.49 ± 0.23 (-2.1σ)`, `cpu -0.64 ± 0.60`, 0 crashes. Enabled in `apps/victory/play-defaults.txt`.
- **`VICTORY_CBUF_ROW_CACHE` (replay `capture-2`, 17 loops, warm, blake3 identical):** `14.66 -> 14.61 ms` (-0.05 ms, flat; NVIDIA driver already coalesces the scalar CBV loads). Reverted.
- **`ru1-1203-1646` (71 pairs, quick ab, level 17.8 ms p50 / 22.8 ms p95 / 234.2 ms CPU):**
  - `VICTORY_REFRESH_SKIP_R2`: `p50 -0.18 ± 0.08 (-2.2σ)`, `mean -0.17 ± 0.08 (-2.1σ)`, `p95 -0.11 ± 0.13`, `cpu -0.64 ± 0.52`, `list -0.38 ± 0.23`, `submit -0.04 ± 0.03`, `ours -0.15 ± 0.05 (-2.9σ)`. Enabled in `apps/victory/play-defaults.txt`.
  - `VICTORY_READY_UAV`: `p50 +0.16 ± 0.08 (+1.9σ)`, `cpu +0.48 ± 0.52`. Reverted.
- **`lt1-1203-1713` (74 pairs, quick ab, level 17.6 ms p50 / 22.4 ms p95 / 226.9 ms CPU / 83.4 ms list / 12.5 ms submit):**
  - `VICTORY_TABLE_WORDS_REUSE`: `p50 -0.33 ± 0.10 (-3.3σ)`, `mean -0.30 ± 0.10 (-3.2σ)`, `p95 -0.30 ± 0.13 (-2.3σ)`, `cpu -4.00 ± 0.87 (-4.6σ)`, `list -4.74 ± 0.33 (-14.4σ)`, `submit -0.44 ± 0.04 (-11.8σ)`. Enabled in `apps/victory/play-defaults.txt`.
  - `VICTORY_NO_DEAD_TWINS`: `p50 -0.07 ± 0.10`, `p95 -0.24 ± 0.13 (-1.8σ)`, `cpu -0.90 ± 0.87`, `list -1.28 ± 0.33 (-3.9σ)`, `submit -0.09 ± 0.04 (-2.4σ)`. Enabled in `apps/victory/play-defaults.txt`.
- **`lt2-1203-1724` (73 pairs, quick ab, level 17.8 ms p50 / 22.9 ms p95 / 228.5 ms CPU / 81.0 ms list / 12.2 ms submit):** `VICTORY_FOUND_RANGE` (`p50 +0.08`, `p95 -0.02`, `list -0.56 ± 0.36`) and `VICTORY_LISTED_ONE_LOOKUP` (`p50 +0.06`, `p95 +0.22`, `list -0.10`): flat within noise; reverted.

## The title's frame path at the floor and under load (3/12 evening, from logs only, no run)

Question: the title's frame is over 16.7 ms at p95 even when we draw nothing (ng1: p95 17.4). Is the floor the title's own or ours?
- [seen] The present thread (lm0 flight dump, tid 2860) presents and submits; our spans on it are 0.5 to 1.8 ms a frame, all waiting for our line to send the previous present. Fastest fifth of lm0 frames 12.5 ms (present wait 0.71), median 18.4 (0.47), slowest 5 % 23.6 (1.79): of the +5.25 ms of a slow frame, 1.3 is our wait and 3.9 is in no span of ours.
- [seen] Under load (uswide-1203-1334) the title waits 2.0 to 3.1 ms a frame in presents: the cycle is our line (victory-submit about 97 % busy).
- [seen] At the floor the line is light (submit 8.8, list CPU 21 ms a frame), so the cycle is the title's chain: render thread, five recorders held to logical CPUs 8 to 12, workers at priority +2 on all CPUs. In the one full-load trace, 6.4 of the recorders' 9.85 ms were ready but not running.
- [seen] PRESENT_DEADLINE (default) puts the floor's calm-phase p95 at 16.84 to 16.90 (pdl-1203-0035), against 17.59 without it.
- [inf] A ms of our CPU a frame is worth 0.045 to 0.055 ms of p95 (burnq); the floor's 0.2 ms over 16.7 would need 14 ms less of our CPU at the floor, which nothing of ours offers.
- Open: the placement switches (TITLE_RECORD_PRIORITY, TITLE_RECORD_WIDE, TITLE_WIDE) were measured when the card was the wall (slope 0.02 to 0.03), never with the CPU as the wall. VICTORY_TITLE_SPLIT=1 (claude/title-path, off) splits the present thread's frame into running, our present wait, our frame wait and the rest, every 240 presents, about 1 us a frame. The run that settles it: PROFILE=1 QUICK=1 capture.sh tp1 VICTORY_NULL_DRAWS=1 VICTORY_NULL_GPU_CS=1 VICTORY_FRAME_INTERVAL_MS=16.667 VICTORY_TITLE_SPLIT=1, then waitchain and critpath.py: recorders ready-not-running under 1 ms means the floor is the title's; 1.5 ms or more means an in-run A/B of the three placement switches.

### tp1-1203-1632 (VICTORY_TITLE_SPLIT at the floor): void as a floor

# claude/title-path: tp1-1203-1632 (3/12) and the title's present thread

Sources: D:/VIctory-data/profile/tp1-1203-1632 (game.log, report.md, waitchain/report.txt and cache.bin made with pid 19396 of the game; WC_PID env var added to tools/waitchain Extract.cs because the tool took the last victory.exe, a 6-thread launcher process), flight dump runner/flight-19396-freeze-3.json, lm0-1203-1203-1151 presentmon.csv and flight-5548-at-2.json, code of frame.rs, queue/behind.rs, host/send_thread.rs. No new run.

## 1. Why the present thread waited a whole interval in tp1: the run was not at the floor

- The world never loaded: report.md "world starts at never", 0 draws a frame, screen.png 14 KB (black), 9 freezes in load (15 s to 287 s), 62 submissions a frame with 25 MB of copies a frame ("preparing 11.3 ms: copies 8.3 ms 25.6 MB"). It is the title's load/stream phase, not a world with the draws taken out.
- Paging: Memory Pages Input/sec 168,625 on average (normal runs 2,900 to 4,600: lm0, uswide, cprof2), available 5.9 GB at the end, committed 41.5 GB. The trace shows it: on the critical path 4.7 ms a frame of Ntfs waits (list threads 1.55, dstorage 1.46, the launcher-side 0.91, victory-submit 0.83) and the title's own Sleep (NtDelayExecution) 5.4 ms and WaitForSingleObject 2.3 ms a frame. The title thread's "rest" 14 to 16 ms in title_split is these.
- It is the line, not our pacing. In the world phase (wall 30 to 34 ms): "threads of the title waited 3.1 ms for room in the line, 15.5 ms at presents"; the line thread worked 15.4 ms and 7.4 ms more taking lists out, 22.8 ms of its 31; flight-19396-freeze-3 (211 frames, p50 29.8, p95 36.9): victory-submit "the line: submissions joined" 15.9 ms a frame, heap-sync records 14.1, six list threads 5.6 to 8.5 ms each (50 lists a frame each), the title's "a present waits for the one before it to be sent" 15.9 ms. The title's present waits for the line to send the frame before, and that takes about a frame and a half here.
- It is not the clock. (a) The slow-phase lines say "our frame wait 0.00": the title's flip and origin waits ended at once (frame.rs: a wait for an event that happened since the last one ends on the tick that passed, "tick -= 1, wait = ZERO"), so no sleep of ours stands in the frame. (b) `hold_present` holds only when the present arrives before its tick (`arrived < 0`); a late one is not held (frame.rs 454: "nothing to hold"). (c) The frame times are not on the 16.67 grid: the lines' walls are 27.1, 29.5, 30.1, 31.1, 31.9, 32.9, 34.4, 34.7 ms, continuous, not 33.3. (d) Early phases (title idle in a menu) read wall 16.67 with frame wait 16.6: that is the clock doing its job.
- PROFILE=1 (wpr with stacks, 1.79 M thread activities in 16.5 s) and the quick-diag build (diagnostics inflate thread time about 2.4 times, findings.md) are on top: the process took 98 s of CPU in 16.5 s (6 logical CPUs, about 190 ms a frame) with the trace on. Their share is not separated (no run without them in this state). The paging is not theirs: page-ins are the title's streaming.

Verdict: tp1 says nothing about the floor. Do not use it to size the title's chain. Its only use: the line (submit chain with 25 MB of copies a frame) sets the frame whenever the title streams.

## 2. Does a late frame cost a whole interval?

No, not in the code and not in the data.
- frame.rs: ticks are absolute; a late wait ends on the tick that passed, so a frame late by x ms costs x ms and the next one starts at once.
- lm0 PresentMon (4,610 frames after the first 300, all "Composed: Flip"): MsBetweenPresents mean 18.41, p50 18.09, p95 25.90. After a frame over 22 ms (915 cases) the next one averages 16.22 ms (a catch-up, not a second long frame). Pairs of frames sum to 31.4 (p5), 35.7 (p50), 46.1 (p95). Frames of 30 to 40 ms are 1.3 percent, 25 to 30 are 5.7 percent: they do not cluster at 33.3.
- The 6.25 ms steps are the screen: MsBetweenDisplayChange is 67 percent in 18 to 20 ms and 19 percent in 10 to 14 (a 160 Hz panel, Composed: Flip, so DWM picks the refresh); MsBetweenPresents is not on the grid (20 percent within 0.6 ms of a multiple of 6.25, chance level). The line's own "present" marks in the flight dump look quantized (12.5 / 18.75 / 25) because Present(0,0) in composed flip returns at the panel's refresh: that is the display, and it is why the display-change column of composed runs says nothing about the clock (as in findings.md for pdl-1203-0035).
- pnb1-1203-1609 has no PresentMon file and no flight dump here: not checked.
- lm0 is not at the tick: mean 18.4 against 16.67, only 14.5 percent of frames under 14 ms. Its slow 5 percent are CPU (list threads stretched 1.3 times, the wait for a core), as findings.md "The slow 5 percent of lm0" says; present_deadline held 53 of about 54 presents a second there (mean 3.5 ms) on the send thread, which does not delay the title more than the present wait (0.47 ms median, 1.79 in the slow fifth).
So there is no whole-interval lever in pacing. Nothing built.

## 3. Recorders and the three placement switches (trace of tp1, 530 frames of 31 ms)

- The five title threads that look like the recorders (unnamed, 1.6 to 1.9 s of CPU each in 16.46 s, blocked 12.1 to 12.9 s in 1,459 to 1,740 waits, about 3.2 waits a frame; found by their counts, mask not checked in this log): ready and not running 0.575, 0.484, 0.409, 0.380, 0.372 s: 2.22 s in all, 4.2 ms of thread time a frame, 0.84 ms each a frame (2.3 to 3.5 percent of their time).
- On the critical path walked from the present (critpath.py, 431 frames of 31.2 ms): running 13.3 ms (victory-submit 4.21, relay 2.30, list 1.61, records 1.48, title 1.30, heap-sync 0.60, aside 0.55, views 0.54), ready and not running 1.5 ms (title 0.61, records 0.29, submit 0.17, list 0.13, relay 0.12), waiting 15.7 ms (title 8.45: Sleep 5.43, WaitForSingleObject 2.30 and 0.67; disk waits 4.7). Title ready on the path is 0.61 ms a frame, all title threads together.
- Verdict on VICTORY_TITLE_RECORD_PRIORITY, VICTORY_TITLE_RECORD_WIDE, VICTORY_TITLE_WIDE: in this state they cannot win 0.3 ms, because the title's ready time on the chain is 0.61 ms and the chain is held by disk and Sleep waits; at the slope of 0.05 a ms their ceiling is far under the noise. Not run, not repeated. At the real floor they are still open (the full-load trace of 2/12 had the recorders 6.4 of 9.85 ms ready on a 33 ms window; one trace in a loaded world with no paging is what decides). Measure first: a trace of the floor with the world loaded and Pages Input under 5,000 a second.

## 4. What the next floor run needs (one run, only if the owner allows)

Same line as before, with the memory settled: wait until the world is loaded (draws or fps line stable, report.md "world starts" present), check paging.csv (Pages Input under 5,000 a second) and that nothing else is running; quick build with `--features ab` instead of quick-diag when the A/B or title_split is all that is needed (title_split works in both); `PROFILE=1 QUICK=1 capture.sh tp2 VICTORY_NULL_DRAWS=1 VICTORY_NULL_GPU_CS=1 VICTORY_FRAME_INTERVAL_MS=16.667 VICTORY_TITLE_SPLIT=1`, then `WC_PID=<game pid> run.ps1` (the tool now takes the pid from that variable) and critpath.py. If the loaded world cannot be reached in the trace run, the title_split lines alone without PROFILE=1 give the present thread's split.

### tp2-1203-1645 (the same floor, no trace, memory settled: 23.4 GB free, Pages Input under 750/s)

p50 26.4, p95 31.8 ms. The present thread a frame: running 0.2, our present wait 12.7 to 15.7, our frame wait 0, rest 11 to 14. The black screen and "world starts at never" of tp1 and tp2 are the NULL_DRAWS switch itself (0 draws a frame), not a load that never ended, so tp1's "void" reading was about its paging, not the world. With today's defaults NULL_DRAWS + NULL_GPU_CS no longer gives the floor ng1 gave (16.5 mean): the line holds the present 13 ms a frame without draws, more than the 2 to 3 ms it holds with draws (uswide), so the switches now leave the line a slower path than the real one and the floor cannot be read with them. Not chased further: the real frame's lever is the line under load, which is the other fronts' work.


### The p95 tail as such (3/12, claude/tail, from logs only)

# tail (claude/tail, 3/12): a cauda p95 - p50, classificada. Sem codigo, sem corrida.

Dados: presentmon.csv de lm0-1203-1203-1151 (4.609 frames, p50 18,09, p90 24,02, p95 25,92), 40 runs de 3/12 com presentmon + paging.csv, 8 dumps de voo (flight-*-at-N, 47 frames acima do p95 de 951), game.log de lm0. Tudo lido; nada rodado.

## Resposta curta
Nao ha causa discreta nem tarefa periodica nossa que caia num frame e explique a cauda. Nenhuma correcao prevista acima de 0,3 ms de p95. Nada foi construido; nada a empurrar.

## O que foi medido
1. **Periodicidade (lm0, PresentMon).** Fase dos frames acima do p90 dentro do segundo: 37 a 59 por faixa de 100 ms (media 46), plana. ACF do frame-time sem a tendencia: lag 1 -0,60, lag 2 +0,26 (par longo/curto), depois |r| <= 0,08 em todo lag ate 240 frames (maiores: lag 4 0,08, lag 16 0,076). Sem pico em 1 s, 5 s ou N frames. Frames acima do p90: 351 isolados, 50 em par, 3 em trio. Um trabalho periodico nosso (sweep, stats, trim) apareceria como pico; nao ha.
2. **Eventos discretos na janela medida de lm0 (85 s, game.log).** Traducoes de shader: 0. Pipelines de host criados: 7 (3 s distintos). Copias de buffer do host: 26 linhas. Readback de textura: 8 por segundo, constante, sem correlacao com frame lento (r -0,77 so porque cai no fim). Nada disso chega perto de 5 % dos frames (230).
3. **Paradas grandes nas spans do voo (8 dumps, p95 de cada dump, 47 frames lentos contra 951).** Frames com uma span da categoria acima de 5 ms (lento / resto): espera por voos que ele le 2/47 (4 %) contra 51/951 (5 %); a varredura 0/47 contra 0/951; espera do fecho da lista pelas views do heap 18/47 (38 %) contra 146/951 (15 %); apresentacao do titulo esperando o envio anterior 14/47 (30 %) contra 80/951 (8 %); records do heap-sync 23/47 (49 %) contra 145/951 (15 %). Voos e varredura nao discriminam. As tres que discriminam sao sintomas de fila (o titulo e as listas esperam a linha), no mesmo sentido do achado de 3/12 (ate +1,3 ms de espera de present).
4. **Em lm0, os 2 frames de 23 a 25 ms com espera de 13 a 15 ms em "waiting for landings: title memory read" (linha esperando voos que leem memoria do titulo)** sao 2 de 141; o interval deles foi so 24,6 e 23,3: a fila absorve. Pertence a retorno/relay (fora do meu escopo).
5. **Frame lento = mais listas entre dois presents, na mesma taxa.** Listas fechadas por ms: 4,8 (lento) contra 4,8 (resto) em lm0 e nos dumps 9056 (4,82/4,79), 9112 (4,22/4,37), 11268 (4,63/4,77), 7592 (3,94/3,90). Listas por frame lento 125 a 145 contra 83 a 87; o interval segue (24 listas = 10 ms, 85 = 18, 138 = 28). O present da linha vem 0,2 ms depois do ultimo fecho de lista. Leitura (inferida, nao provada): as listas saem a taxa quase fixa; o present da linha as agrupa de forma irregular (par longo/curto). A taxa e o teto da cadeia de listas (6 threads 90 % em span, 22 de 23,6 ms), nao um bloco de trabalho nosso que cresce. Alinhado com a conta de CPU de 3/12 (0,05 ms de p95 por ms de CPU).
6. **Paginacao do PC (paging.csv, 40 runs de 3/12).** Em lm0 49 % dos 5 % mais lentos (113 de 230) estao nos ultimos 8 s (Pages Input 9 a 21 mil por s contra mediana 855; fps cai de 55 para 45 e fica; disponivel 4,5 GB). Sem esses segundos o p95 de lm0 e 24,86 em vez de 25,92 (-1,06). Nas outras runs o p95 sem os segundos de paginacao (> 3.000 paginas/s) muda -0,1 a -0,6 (ms1 -0,6, ms2 -0,5, pdl-0052 -0,6, lm1 -0,3, o resto <= 0,2). Media sobre as 40 runs: < 0,2 ms. E memoria (outra frente), nao se constroi aqui.
7. **Tarefas periodicas de ns no codigo (lista, custo).** Todas fora do caminho do frame ou sem custo de frame:
   - varredura 1 s (host.rs sweep, 6 partes; SWEEP_WORKER=1 ja liga; antes 19 a 24 ms de uma vez): no dump de lm0 a span "submit: the sweep" tem 11 marcas, max 3,2 ms, 1 frame por segundo (1,7 % dos frames, abaixo dos 5 % que movem o p95: previsto 0,0). SWEEP_SPREAD existe, desligada.
   - frame meter 1 s: 0,024 ms por frame, max 0,28 ms.
   - linha de voo / stats a cada 1 s (flight.rs, anel + estampas da placa; log async), memcensus (so com MEM_CENSUS), upcheck 1 s, watch.rs 1 s, texture let_go_idle 1 s, pipeline trim_library 1 s: dentro da varredura ou da thread de apresentacao, nenhuma span acima de 0,3 ms nos dumps.
   - 5 s: fg.rs, frame.rs, dirty.rs, host.rs:5140, draw.rs:4444 (sala da placa); 10 s: streamline, bvh, ambient, inplace: so linhas de log, sem span visivel.
   Previsao de cada uma: <= 1 frame por segundo, abaixo do 1/20 de frames que um p95 exige: 0,0 ms.

## Modelo
p95 so cai se mais de 5 % dos frames perderem a causa. Causas medidas: varredura 1,7 % dos frames (+<= 3 ms) = 0; espera de voos/retorno 4 % (+<= 8 ms) = 0 a 0,1; paginacao: lm0 -1,06 so la, < 0,2 de media; traducao/pipeline 0. O que resta e o trecho 3,9 ms fora de span de ns de findings, que a conta de CPU (burnq: 1 CPU = 0,9 ms de p50, 1,0 a 1,2 de p95) atribui a espera por nucleo, ja sem corte >= 6 ms de CPU a oferecer.

## Unica corrida (so se o dono liberar)
Duas chaves ja no codigo que miram a espera por nucleo na cadeia e nunca foram medidas (cores.rs: HELPERS_LOW poe abaixo do titulo as threads sem espera de frame; TITLE_BOOST religa o boost do processo). Previsao: 3 a 5 ms de CPU movida de ordem = 0,15 a 0,25 ms de p95, perto do ruido (0,3); medir antes de ligar.

    bash D:/VIctory-data/abrun.sh tl2 150 "HELPERS_LOW TITLE_BOOST"

(build quick com --features ab; ver docs/measuring.md.)

## PGO confirmation (Series S) and Series X ceiling / fixes (3/12 evening)

- **`pgo1203-1203-1746` (PGO release, Series S, PresentMon 1,491 frames clean 25 s window):** `MsBetweenPresents` **mean 16.70 ms, p50 16.67 ms (60.0 fps), p95 18.66 ms**, p99 23.17 ms, max 31.7 ms; `MsCPUBusy` p50 16.35 / p95 18.13 ms; `MsGPUBusy` mean 14.33 ms; 0 freezes, 0 crashes; 73.6 % of frames arrived before the 16.67 ms tick (median -3.0 ms). First 15 s (~3,300-3,430 draws/frame): p95 16.82-16.91 ms; last 5 s (3,696 draws/frame + paging 3-4k/s): p95 23.14 ms.
- **`pgo1203u-1203-1810` (`ustack` 15 s @ 200 Hz on PGO release, 69 threads, 2,125 running samples):** excluding 12.3 % `NtUserGetMessage`, `victory-list-*` is 62.7 % of active `victory-*` CPU (`State::tables` 23.8 % incl / 8.2 % self, `make_twinned` 8.1 %, `readable_now` 4.9 %, `mirror_after/inner` 3.6 %, `D3D12CoreCreateLayeredDevice` 3.3 %, `close_bookkeeping` 2.5 %), `land::Pool::help` + `relay_worker` 14.5 %, `victory-submit` 8.9 %, `shadow::lookup` 5.8 % incl / 4.7 % self across all threads.
- **Series X boot & ring fixes (`upload.rs`, `memory.rs`, `console.rs`, `native_r2.rs`):**
  - `sx0`/`sx3`/`sx4`: Series X filled `[4 GiB, 2^37)` before `Upload::new` allocated its arenas (`E-GPU-UPLOAD-MEMORY-LISTS-UPLOADS-WHERE`, error=8). Pre-reserving 96 MiB in `upload::pre_reserve()` on `Console::SeriesX` and keeping unreachable `memory.rs` arenas above `2^37` fixed the boot crash cleanly (`sx5`, `sx6`).
  - `sx5`: Series X allocates ~2.63 MB/frame of descriptor tables (vs ~1.80 MB on Series S), overflowing the 8 MiB `native_r2` ring into 18,632 waits of 16 ms (297.5 s total) and 10,259 BAR reads/frame (0.1 fps). Defaulting `VICTORY_NATIVE_R2_GAP_MB` to 16 on `Console::SeriesX` eliminated all give-ups and BAR reads (`sx6`: 0 give-ups, 0 BAR reads, 0 freezes, 34.4 fps).
- **`sxab1-1203-1846` (Series X factorial A/B, 78-81 pairs, quick ab, level 31.0 ms p50 / 35.7 ms p95 / 268.9 ms CPU / 88.0 ms list / 14.4 ms submit):**
  - `VICTORY_LOOSE_CACHE=1`: `p50 -0.21 ± 0.08 (-2.7σ)`, `mean -0.24 ± 0.09 (-2.7σ)`, `p95 -0.48 ± 0.29 (-1.6σ)`, `cpu -1.57 ± 0.99`, `list -0.83 ± 0.35 (-2.4σ)`, `submit -0.11 ± 0.06 (-1.7σ)`, `ours -0.41 ± 0.18 (-2.3σ)`. Enabled in `apps/victory/play-defaults.txt`.
  - `VICTORY_HELPERS_LOW`: `p50 +0.02`, `p95 +0.50`, `cpu +1.80`: rejected.
  - `VICTORY_TITLE_BOOST`: `p50 +0.21 ± 0.08 (+2.6σ)`, `mean +0.28 ± 0.09 (+3.0σ)`: rejected.
- **Series X GPU hardware ceiling (`sx6`, `sx7`, `sxvram`, `sxtop-1203-1855`):**
  - `sx6`/`sx7`/`sxvram` (quick release, 3840x2160 DLSS Performance = 1920x1080 internal): p50 **29.2 ms (34.2 fps)**, p95 **33.7-34.0 ms**, GPU **94.8 % SM at 146 W**, VRAM 9.0-9.1 GB (+3.5-3.7 GB shared).
  - `sxtop-1203-1855` (`TIMING=lite`, `VICTORY_CARD_BUFFERS_MB=2048`): **25.3 ms/frame** across **1,360 flat title GPU command kinds** (`indirect` 13.2 ms in 4,319, `dispatch` 8.2 ms in 1,441, `mesh` 1.8 ms in 594, `draw` 1.5 ms in 162, `alias` 0.4 ms, `indexed` 0.2 ms, `copy` 0.1 ms; top command 3.23 ms, #2 0.89 ms, #3 0.87 ms) plus **3.22 ms DLSS 4K** (`sxdiag`). The title's own 4K GPU shaders alone exceed the 14.28 ms (70 fps) budget by ~2x on an RTX 4070 SUPER without lowering picture quality.


## fd1-1203-2018: what the slow 5 % of frames are made of (3/12 night, PGO release c3983cc6, 14 flight dumps 4 s apart, PresentMon 60 s)

Run: the player's exe (same hash as target/release), launcher defaults, street save, `FLIGHT_DUMP_AT=60,64,..,112`; nobody used the PC, yet PresentMon says "Composed: Flip" for every frame, not the independent flip of pgo1203 (cause not known; the spin runs of the same night show it too). Screen p50 17.71, p95 21.48, p99 24.08 ms; 3,646 draws a frame (pgo1203: 3,466). [seen]
- **The card is at the wall in this run, too:** MsGPUBusy mean 16.52, p95 17.60 (pgo1203: 14.33). The slow 5 % have the card busy 16.95 against 16.36 for the fastest half, but waiting 4.69 ms against 0.53: the slow frames are the card starved by our CPU chain on top of a card that has no room left. [seen, PresentMon]
- **Per frame from the dumps (2,281 frames, slow 5 % = 23.8 ms, middle 30-60 % = 17.5 ms):** each of the six list threads is busy 18.4 against 12.1 ms (77 % against 69 % of the frame); `victory-submit` 14.3 against 9.9, the relay 10.6 against 8.0, heap-sync 5.8 against 3.8. [seen]
- **More lists and dearer lists:** title closes 153.7 against 129.1 a frame (+19 %); list translation spans 383 against 302, 0.287 against 0.239 ms each (+20 %); translating 110 against 72 ms of thread time a frame (+53 %). Lists per ms of frame fall from 7.4 to 6.5. [seen] The rise of the cost per translation in heavy frames is contention (cores shared with the title's recorders, cold memory), not a site of ours [inf; the profiles of 3/12 name no site above 1 ms].
- **Not the cause:** waits on landings or flights in the slow frames are 0.7 ms each, the title's present waiting for ours 0.9 ms; streaming threads 0.4 to 0.6 ms each. [seen]

Reading: p95 at 60 needs both walls lowered: the card's 16.5 ms (no room under 16.67 in this scene) and the list threads' cost per list, which rises in the heavy frames. Micro-cuts of the list path are exhausted (tried.md, 3/12 night).

## claude/card-idle: what the card waits for, by bound arms in the replay (4/12, rec1203/capture-2, replay only, no game run)

Nsight r8 (30/11, read again through its metrics, 2.9 frames): the front end stalls 39.3 % of the time on WFI commands (`fe__cycles_stalled_cmd_wfi_queue_sync`), 1,847 go-idle commands (640 a frame, about 12 us of drain each) and 1,127 subchannel switches (390 a frame); 22,006 dispatches and 9,996 draws. Per frame the listing of capture-2 has 2,215 barrier calls (941 global UAV), 1,502 transitions, 642 copies, 65 clears, 1,726 root signature sets (16 repeat the one before), 2,948 pipeline sets, 114 switches between compute and draw work and about 270 between copies or clears and other work.

`VICTORY_REPLAY_X=<words joined by +>` (new, replay only, `play.rs`) leaves out one kind of command or barrier. Medians of 13 loops, `--buffers vram --only-buffers "name=bytes a submission sends up" --awake`, two runs each, picture the same bytes as presented in every arm. Base 15.2 to 15.5 ms (five runs).

| arm | left out | ms | against base |
|---|---|---|---|
| `notex` (texture moves 8 <-> 192, 689) | | 15.2 | 0 |
| `bufrest` (64) | | 15.3 to 15.8 | noise |
| `bufcopy` (buffer moves in copy states, 533) | | 15.0 | -0.2 |
| `nocopy` / `noclear+nowrite` / all three (642 / 107) | | 15.3 / 15.1 / 14.8 | -0.2 / -0.4 / -0.7 |
| `bufind` (216 moves of our clamp scratch buffers into and out of indirect-argument state) | | 13.5 to 13.9 | -1.6 |
| `bufenh` (the same 216 as enhanced buffer barriers, same sync) | | 15.25 | 0 |
| `nouav` (977) | | 14.1 | -1.1 |
| `nobuf+notex` | | 13.1 | -2.2 |
| `nobuf+nouav` | | 13.2 | -2.1 |
| `nobuf+notex+nouav` (2,479) | | 11.65 | -3.6 |
| `tiny` (every dispatch of one group) | | 9.6 | -5.7: the work in the groups; 9.6 is the floor of the commands |

Reading. (1) Texture state moves, copies, clears, immediate writes and subchannel switches are not the card's waits: together under 1 ms. (2) The waits are the sync of the barriers: bounds that leave out the sync (`nouav`, `bufind`, `nobuf`) win 1 to 3.6 ms, but they let a pass start before the one it needs has ended, so they bound, they do not cut. (3) The clamp scratch moves: the same sync as an enhanced barrier costs exactly the same (`bufenh` 0.00), so changing the kind of barrier gains nothing; only fewer round trips help, and the clamps' own bound (`--skip-clamps`, passes and moves together) is -0.5 ms, which is what `CLAMP_RANGE` (off, built) aims at. The 1.6 ms of `bufind` is the sync removed, not a cost the clamp can lose. (4) What is left is the title's own 1,000 UAV barriers and 800 buffer moves between its small dispatches; each is a real read-after-write unless the bindless indices prove otherwise (card-xlate, card-cut2). No exact cut of 0.5 ms or more was found on the card, so no live switch was built and no game run was made (the owner asked for none).
- Answering at the source is not possible (read from the title's image, 3/12): it opens one icon movie, `gamepad_icons%s.gfx`,
  and the suffix is a constant string (`_xboxseriesx`) held in a loader state, not the answer to a device query; the
  image has no other suffix, so there is no PlayStation set to ask for. The meshes stay the way to a PlayStation icon.
- A trigger icon is two letters (L or R, and T): on a PlayStation pad the T is dropped with the L or R replaced by L2 or R2.
- Done after that (3/12, not run in the game): a triangle not of the title's shapes is a loose group, so a prompt drawn
  with other meshes is found; `redraw` only looks at recording (finds an icon, sizes its scratch, a quarter more) and the
  draw is made at the submission (`Step::Host`) from the bytes then, or as recording saw it if they do not fit.
- The d-pad, Menu, View, badges, hold prompts and other glyph sizes are not in the tables, and cannot be derived offline:
  the hash is of the title's own tessellation of its movie. One run collects them (diagnostics build: `cargo build
  --locked --profile diag -p victory --features diagnostics`): `set "VICTORY_DUMP_UI=D:\VIctory-data\ui-shapes" &&
  Play-VIctory.cmd diag`, some three minutes through the pause menu, map, phone and a held-button prompt. Then
  `python scripts/ui-shapes.py D:\VIctory-data\ui-shapes` writes `sheet.png`: each icon as drawn, its hashes under it,
  the known ones left out. Name each from the picture and add it to `GLYPHS`.

## claude/barrier-proof: can the title's own waits be told needless? (4/12, rec1203/capture-2, capture read only, no card and no game run)

`victory replay <capture> --hazards --flow-slots <n>` (new, `replay/play/look.rs`, reads `frame.bin` alone) walks every list: for each wait (legacy unordered-access barrier or global enhanced barrier) between two commands that run shaders it asks whether the second touches what the first and the commands joined to it since the last kept wait wrote, or writes what they read; if not, the wait could go and the two join. What a command touches is its root views and the heap slots a root constant leads to (`n` slots from each place, UAV slot = write, SRV or CBV slot = read, resource by number). A copy, clear or resolve, a root view at an unknown address and a command with nothing resolved touch everything.

Frame: 1,111 waits, 6,711 shader commands (5 touching everything), 765 waits with work on both sides, 46 followed another wait, 125 end a list. Waits that could go, by width of reach: 1 slot 380, 2 slots 296, 4 slots 199, 8 slots 125, 16 slots 84, 32 slots 55, 64 slots 20. The count falls with every slot added, so it says how little the question is settled by the capture: the widths below 8 are not sound (a table is wider than that, and a program that picks its views by an index it computes reaches the whole heap: 1,649 of the 2,763 compute programs of the title's own containers, `native/pieces.rs`). A sound reach is 64 slots or the heap, so 20 of 1,111 (2 %); the unsound floor of one slot is 34 %.

Arithmetic. Leaving out every unordered-access wait is -1.1 ms (replay, "claude/card-idle"). At the sound reach 2 % of it is 0.02 ms; at the unsound floor 34 % is 0.37 ms, and a program-level proof (what a program's table ranges and its computed indices reach) can only land between the two. Under the noise of 0.3 ms, so no switch was built. Checked beside it: the console's pipeline sync calls (`list.rs` `sync`, methods 0x408 and 0x410, shapes flags 0x700000, 0x100000, 0xc380, 0xc3c0, 0xc280 with control 0, 0x20000, 0x80020000 in the logs of 27/11) and every title barrier call that names a buffer are all made one global unordered-access barrier (`list.rs` `barrier`, `record_shader_wait`), unless the list's last record is a wait already (`shader_wait_due`). Whether some of those syncs ask only for a cache flush cannot be read from the flags without the console documentation; the card does not charge the scope of a wait but its drain (card-cut2: a narrower enhanced barrier, 0.0 ms), so a flush-only sync turned into no wait is a hazard question again, which the numbers above settle at under 0.4 ms. Not run: any card measurement of a dropped wait.

## Table ring waits, pooled list buffers, removal log (4/12, an outside contribution, reviewed)

- `r2gap`: a call that found the next slab short of its three presents waited the whole 16 ms and then went to the title's allocator; every later call of that frame did the same, since no present can come while the frame records (16 ms times the calls, up to 9.28 s on one thread at a world entry on an RTX 3060, 3,112 ms worst entry frame, 470.5 ms after). Now such a call goes to the title's allocator at once, and a slab waited for on the card is waited for once a frame. The price is tables in card memory for those calls (0.5 to 1.6 microseconds a record read), the same as after a wait. `busy`'s second count may now pass its first.
- With `uav_pool` (on with `VICTORY_BLOCKS_AHEAD`) the indirect batch buffers and card scratch chunks of a list are cut from the card pool too (see `uav_pool`'s comment): 51.6 committed buffers a frame to 0 to 0.23 on that entry. Not measured here, and not the VRAM the long-lived pieces hold in the pool's blocks.
- `log_removal_context` holds a lock to its end, so a second thread's failure does not end the run before the first has said the removal data.
- `panel.ps1`: the prebuilt path with DLSS (no frame generation there) sets `VICTORY_STREAMLINE_PRESENT=1`, as Series X does without frame generation.
- Left out on review: a table of GPU tiers by name that moved `VICTORY_NATIVE_R2_GAP_MB` (8 to 12 on Series S) and the `VICTORY_FIRST_SEND_LEAN` threshold (24 to 12 GB) for mid cards. The second is a RAM matter, not the card's (1 GiB made ahead in place of 256 MB on PCs with 12 to 24 GB available, against the 16 GB target); the first, if wanted, is one default for every card after a measure.
- Gates: build (clippy -D warnings, core and gpu), the ring test, policy. Run pr5-1204-1113 (release, not PGO, Series S, default window, no A/B: none of it has a switch): no crash, no freeze, picture right; p50 18.5 ms, p95 28.6, p99 31.4 over 1,076 frames; the ring 5 waits (19 ms in all) and 0 calls to the title's allocator in the whole run. The PC had 3.6 GB available and 4,583 pages read a second in the window, so the number is not one to compare. The list-buffer counts are not in a release log: not seen.

## Series X GPU levers: `VICTORY_DLSS_PRESET=e`, `CARD_BUFFERS_MB=1536`, `TIMING=lite` & `flight.rs` attribution (4/12, `sxopt1-1204-1612`)

- **`TIMING=lite` & `flight.rs` root-cause audits (`sxtop-1203-1855`, `sxdiag-1203-1838`):**
  - `indirect [vertex 61f630a887402a5e, pixel 726626738728f2e7]` (`3.23 ms` in `sxtop`) was `VICTORY_GPU_TIMING_LITE` absorbing `dlss::Feature::evaluate` (`3.22–3.24 ms`, stamped only on `stamps::probe(..., P_DLSS)` without `HostList::note_op`) between the last draw of the list and list close. The shader itself is linear (`546` DXIL ops, `0` loops) and `< 0.04 ms` in `capture-2`.
  - `dispatch [compute 34fb51b8a0312e82]` (`0.86 ms` in `sxtop` vs `0.08 ms` in `capture-2`) combined `~0.32 ms` of 4x pixel scaling (`960x540 -> 1920x1080`) with `0.54 ms` of unnoted `ambient::after(Role::Resolve)` dispatches before list close.
  - `our sends` (`14.18 ms` in `sxtop`, `20.23 ms` in `sxdiag`) absorbed `K_COMPUTE` duration because `flight::card` skipped `CARD_LAST_END` updates for `K_COMPUTE` even when `VICTORY_ASYNC_COMPUTE=off` ran compute submissions on the direct queue. Fixed in `crates/victory-gpu/src/flight.rs` (`on_compute_queue = compute && async_compute::tracking()`).
- **`VICTORY_CARD_BUFFERS_MB=1536` (`play-defaults.txt`):** `sxdiag-1203-1838` (`1024 MB`) turned down 3 buffers totaling `190 MB` (including a `90.0 MB` shader-written buffer costing `4.4 ms/frame` CPU snapshots and `12.2 ms/frame` under-flight work). Raising to `1536 MB` covers Series X's `~1,214 MB` with `~320 MB` headroom (`0` buffers turned down in `sxopt1-1204-1612`, VRAM `9.4 GB`).
- **Compare/hash dispatch audit:** `card_split` measures `0.08 ms` hash + `0.41–0.44 ms` compare (`0.49–0.52 ms/frame` total) on Series X; `rec1203/capture-2` replay `--skip-hash-passes` (`-0.53 ms` GPU busy) and `--skip-small-compares` (`-0.24 ms` GPU busy across 361 one-group dispatches) show dispatch overhead is `< 0.3 ms`. Rejected.
- **Series X factorial A/B (`sxopt1-1204-1612`, `quick + ab`, `VICTORY_AB=1.5,VICTORY_DLSS_CNN,VICTORY_CLAMP_PROVED`, 120 s, 3,909 frames, 0 freezes, 0 crashes):**
  - `VICTORY_DLSS_CNN` (CNN Preset E `5` vs default NGX 310 preset): **mean -2.34 ms, median -2.00 ms, sd 1.87, p90 median -2.10 ms, p95 median -2.40 ms, p99 median -2.40 ms (`43/47` pairs better)**; from phase 46 onwards (`34/37` pairs better): **mean -2.56 ms, median -2.60 ms, p95 -2.50 ms**; `flight` DLSS dropped `~2.9 -> ~1.05–1.63 ms`, 0 `E-GPU-DLSS-CNN-REFUSED`. Enabled `VICTORY_DLSS_PRESET=e` in `apps/victory/play-defaults.txt` and added `E (CNN FAST)` to `host/menu.rs` and `scripts/panel.ps1`.
  - `VICTORY_CLAMP_PROVED` (ported from `claude/clamp-safe`, 2,140 executions/frame proved readable-only from phase 46): **mean -0.11 ms, median +0.00 ms, p95 +1.10 ms (`15/33` pairs better)** — flat/noise; stays off by default.

## Warning corrections (4/12): shared waits, idle uploads and Streamline tokens

The reported run used Series X, DLSS performance, frame generation 2x and Reflex boost. Its log is at warning
level, so it does not include cache hit counts or the memory ownership census. Physical RAM available was
0.3–0.8 GiB while commit headroom was 9.6–12.4 GiB. These are different limits: available commit does not rule out
paging. The 57 ms send copied 10 MiB into an existing buffer (`made=false`, allocation time zero); this is not
evidence that a new allocation caused that stall. The `compile` field times all of `HostPipeline::new`, including
cache lookup and locks, and does not establish a driver recompile.

The running launcher executable matched the cached PGO executable by SHA-256, with a modification time of
2026-12-04 17:03 UTC. That predates the RAM reductions in `2ff1d445` (18:06 UTC) and `7711d008` (18:35 UTC), as well
as the later shader policy fixes in `35615e12`. Those changes are included in the rebuilt executable below;
the reported session did not validate them.

- Ambient reflection outcomes and successful probe status are informational. Their first report now uses INFO
  like the periodic report; missing resources and failed passes retain their warnings. `NoDepth` and `Bound`
  are separate counts, not one inside the other. No shader or lighting behavior changes here.
- The shared graphics wait used to reserve its whole remaining budget for one waiter. Other list threads
  could drop draws immediately while that waiter still had time. The existing deadline mode is now the default
  with shared waits: pipelines may finish in parallel until the frame's first wait plus their budget. The
  default graphics budget remains 500 ms; compute and screen budgets keep their own rules. Time between waits
  counts, so a late wait can have less time than under the old accumulated-wait scheme. An older frame cannot
  restart a newer frame's deadline. `VICTORY_PIPELINE_WAIT_DEADLINE=0` restores reservation;
  `VICTORY_PIPELINE_WAIT_SHARED=0` retains the unreserved accumulated waits. Extra slow workers also yield to
  requested compute pipelines. This fixes premature starvation, not the duration of pipeline creation.
- A completed first-send upload no longer stays exempt from the existing spare cap under RAM or commit
  pressure. The largest idle buffer is removed first, preserving small buffers in steady use. With the launcher's
  256 MiB lean reserve the extra saving is between zero and 256 MiB, depending on what remains idle; no in-flight
  memory is released. It does not repeat the old regression that counted a protected reserve but evicted only
  the small buffers around it. Repeated large sends can still require reallocation; no frame-time gain is claimed.
- Streamline tokens are protected through calls that read their index even without optional Reflex markers;
  only the frame index survives across `Present`. The loaded SDK was 2.14.16.0, checked against NVIDIA's
  [matching source](https://github.com/NVIDIA-RTX/Streamline/tree/v2.14.16): `slGetNewFrameToken` reuses a ring,
  while `slReflexSleep` does not read the slot's mutable counter and may release our token lock before sleeping.
  Frame-generation readiness now requires successful constants as well as tags. The reported run already had
  Reflex boost, and its log has no rejected constants: neither fix proves the cause of its internal present
  skips. NVIDIA's [DLSS-G guide, section 13](https://github.com/NVIDIA-RTX/Streamline/blob/v2.14.16/docs/ProgrammingGuideDLSS_G.md)
  allows generated frames to be dropped when presents lose synchronization; `dlfgPresent.cpp` is not in that
  public source. The skip warnings remain visible. None occurred in the confirmation below; one run without
  them does not establish which change, if any, prevented them.

Validation: 923 default GPU unit tests passed. The first parallel diagnostics run passed 1,018 and failed the
unchanged timeline contention and wake-latency tests. The former assumes a spawned thread reaches a lock during
a 20 ms sleep; the latter requires median wake latency below 1.5 ms while other tests run. A full serial
diagnostics run, with the same assertions, passed 1,020 unit tests and one replay test. This does not make those
two timing tests deterministic. Clippy passed for all GPU targets with both default and all features and
`-D warnings`; policy passed for 512 files. The new spare tests were moved to the file's end to satisfy clippy.
Source and lock-order reviews and `git diff --check` also passed.

The first PGO player build completed in 2 min 46 s and its executable and PDB replaced the launcher's copies after
backing up both. Their hashes match the PGO output. The existing profile produced 49 control-flow mismatch
warnings (one in the shader crate, 48 in the GPU crate); those counts were discarded, so this was not a
warning-free PGO build. The player's Series X / DLSS performance / Reflex boost / frame generation 2x settings
were preserved. Preload cached 25,985 shaders with zero translation failures. It made the 12 pipeline states
not already recorded as made, without child crashes; this does not revalidate every cached host state. The
host-library step still logged 19 `E_INVALIDARG` pipeline creation refusals. The same 19 shader pairs were in
the pre-change preload, but a pair alone does not identify the full pipeline description. Their cause remains
open; neither a successful preload exit nor the translation count proves all host states are valid.

Confirmation: `warnings-confirm-213732-1204-1837`, the installed PGO executable, a copy of the player's save,
one run with no crash or device loss. Across 6,029 measured frames, p50 was 29.6 ms (33.8 base fps), p95 50.7 ms,
p99 71.8 ms and max 5,319.8 ms. This is not an A/B comparison or a measured gain. The original save was kept.

- There were no ambient or Streamline warnings. Seven performance-drop records still included 520 ms of
  aggregate pipeline waits across threads, with zero pipeline-related draws dropped in those records. Sampled
  lines showing zero pipelines being made do not prove that no pipeline creation happened between samples.
- Two completed freezes remain: 2,160 ms during loading and 5,351 ms in the world. The latter included 998,213
  system disk page-ins, 3,772 process hard faults and only 0.5 GiB of available physical RAM. Its main sampled
  phase was closing host lists (15,875 ms summed across threads, not elapsed frame time).
- System counters averaged 965 MiB available and 12,148.6 pages read from disk per second in the measured
  window. At the end, process commit was 27.7 GiB and working set 21.7 GiB, including mappings and aliases;
  this working-set figure is not a count of unique physical RAM. No ownership census was captured, so these
  totals cannot identify which allocation to remove.
- Two texture-budget warnings recorded 212 deferred passes by the second report, with 10,273 MiB of card
  memory in use against a 10,947 MiB budget and 5,368 MiB of shared memory. They remain actionable.
- Two slow send takes during loading were INFO: 543 ms (520 ms allocating a 1,024 MiB buffer for a 713 MiB
  payload) and 71 ms (67 ms allocating 128 MiB). Pressure had skipped proactive first-send allocation; this
  demand allocation is different from the 256 MiB lean reserve. It is not marked `ahead` and the existing
  256 MiB spare cap drops it after its submission returns. The new reserve-protection change therefore did
  not act in this load and has no demonstrated saving here.
- The 20 s video samples show the character's hair and scene geometry present; the final screenshot shows
  the night street, vegetation and vehicle. No reference capture was compared, and sampled frames cannot
  rule out flicker or other missing detail.

The capture report initially claimed zero freezes because its parser only accepted the old `freeze over`
message. `scripts/capture/report.py` now accepts both completed-frame formats and the first named phase,
including phase names with apostrophes or commas. The two `still frozen` progress messages are not counted
again. Synthetic old/current lines and the existing capture were checked offline: one load freeze, one world
freeze. Paging, texture pressure and the 60 fps target remain unresolved; their warnings were not suppressed.

The captured runtime summary's `warnings: none` was also wrong in this launch path. `logging.rs` counted
formatted warnings only through its `VICTORY_LOG_FILE` writer. `Play-VIctory.cmd` clears that variable before
launching and redirects stderr to the selected file instead, so the counter received no lines. `frames.rs`
asks for all counted warnings except its own summary, not a special subset. The counter now runs on stderr
exactly once, with the optional file writer left uncounted. ANSI formatting is stripped only from the text
used to read the level and id; emitted bytes keep their colours. The existing writer test covers both file
modes and both ANSI modes, WARN/ERROR with and without an id, INFO containing the word WARN, unchanged bytes
and no double count. All 24 core tests and core clippy passed. This logging-only correction followed the first game
confirmation. The later census used it, but ended without a play-summary line, so that final field remains
verified only by tests. The offline ledger reconciles all 14 WARN lines in the first captured
log. The summary still takes its counter snapshot before it emits its own final pending performance drop;
that newly emitted warning belongs to a later snapshot.

Final workspace validation after the logging change passed 1,873 unit/integration tests (69 ignored), in
series, with clippy for all core/GPU targets and policy for 512 files also passing. Its first attempt exposed
two old test assumptions, corrected only in the fixtures: a structured view at a page plus 8 may already
align to a 456-byte element of its larger shadow window (`4096 + 8 = 9 * 456`), so that case now uses plus 12
and keeps its exact size/span assertions. The pool integration test no longer assumes a shared pool's first
piece is new; its own lifetime, zero-fill and reuse checks remain, and the allocator's local-pool test still
checks the new-piece flag. Both corrected cases and that local-pool test passed separately before the full
workspace run.

The final PGO rebuild completed in 2 min 28 s and the launcher's executable/PDB were updated and checked
against their build-output hashes; `victory --version` passed. Its reused profile emitted 50 control-flow
mismatch warnings (core 1, shader 1, GPU 48). The earlier executable and PDB remain in the confirmation folder,
and the original player files and host libraries remain in the pre-install backup. The only production change
after the recorded game run is the warning counter above; the two GPU fixture changes are test-only.

Before the additional census, memory attribution blocked another justified retention change. At pressure entry there were
2,555 MiB available, 29 MiB of texture staging and 146 MiB of spare scratch. The 3,046 MiB mirror span and
1,778 MiB of GPU textures are not unique physical RAM counts. The existing instruments needed for that split
are `VICTORY_MEM_CENSUS=1`, `VICTORY_RAM_LEDGER=1`, and INFO targets `victory_gpu::memcensus`, `victory_hle`
and `victory_gpu::host::late_line`; the last target owns the send-memory statistics, so enabling only
`victory_gpu::host::send` did not capture them. At that point no second run had been started. Historical censuses are from other
settings and cannot justify discarding live data or increasing the texture budget in this run.

The owner then authorized one additional census, `warnings-memory-221322-1204-1913`, with the installed PGO
build, a separate save copy, the same player settings, `MEM_CENSUS=1`, `RAM_LEDGER=1` and the targets above.
Global working-set cleanup was off. It completed without a crash or device loss. In its 60 s measurement
window, 2,029 frames gave p50 29.3 ms, p95 36.3 ms, p99 39.8 ms and maximum 61.7 ms. This is not an A/B gain:
available RAM started at 21.9 GiB and the median draw count was 6,504, against 5,601 in the first confirmation.
System paging still averaged 923.1 disk page-ins/s with 2,721 MiB available. Six performance-drop warnings
remain, all reporting no pipeline waits. No completed freeze warning was emitted, but the loading window's
performance-drop record contains a 2,218.2 ms frame; absence of a freeze warning is not absence of a stall.

Two Streamline out-of-order warnings recurred in the same SDK thread at 52.985 s. No mutex warning or rejected
constants/tags was logged. The producer, present caller and SDK 2.14.16 public source preserve the frame-index
associations checked above; the internal `dlfgPresent.cpp` branch is unavailable. This census enabled SDK
`streamline=info`, not our `victory_gpu::streamline=info`, and it does not correlate individual presents with
the SDK's internal generated frames. Neither its precise ordering failure nor a causal connection with
paging is established. The warnings stay actionable; no renumbering or pacing change is justified by this log.

Five RAM-ledger samples all show 447 title sections, 7,131 MiB reserved and 6,653 MiB committed, owned and
shown. Freed-but-held and owned-but-unshown are both zero; section sizes of 1, 4 or 16 MiB predict zero
recovery. The final address walk reports these groups (MiB; valid is a virtual-page observation, not unique
physical RAM):

| Holder/class | Committed | Valid |
|---|---:|---:|
| Mapped views below 1 TiB, ownership inferred only from address | 28,147 | 10,730 |
| Untracked private reservations of 1 GiB | 5,159 | 4,392 |
| Known host buffers, excluding BAR | 4,650 | 3,423 |
| Other untracked private | 4,897 | 1,923 |
| Private blocks of 15.8 MiB, previously labelled heap segments | 689 | 679 |
| Untracked write-combined | 5,453 | 305 |
| Known GPU BAR blocks | 3,264 | 3,220 |
| Images/libraries | 669 | 261 |
| Other mapped views/files | 11 | 1 |

The ledger's 13,787 MiB private-valid total minus 3,220 MiB BAR is 10,567 MiB, close to the independently sampled
10,595 MiB private working set. Do not subtract BAR from that private-working-set counter again. The 1 GiB
reservation classification does not prove that all its bytes belong to pipelines. Cumulative maker totals
are allocations since startup, not live retention. Of 864 MiB two-sided CPU copies, 703 MiB have recorded
landing-merge reads; the 160 MiB old copies with none are not proven unused because submission uploads also
read `Shadow::card_data` without `note_read`. GPU reads of host windows are outside those CPU counters too.
There are 4,076 live pipelines, 2,259 unbound for over 60 s and none for over 300 s. Their borrowed ownership
and unproven driver reclamation do not permit a safe idle eviction.

The diagnostic labels now reflect those limits: `mi_process_info` reports the process; private addresses below
1 TiB are not attributed to the title; division by `ShareCount` is explicitly weighted, not deduplicated RAM;
and uninstrumented reads are not called absent. Microsoft documents `ShareCount` as the number of sharing
processes, at most seven ([API](https://learn.microsoft.com/en-us/windows/win32/api/psapi/ns-psapi-psapi_working_set_ex_block));
mimalloc documents the scope of [`mi_process_info`](https://microsoft.github.io/mimalloc/group__stats.html).

One capacity correction is justified without discarding data. A new demand send above the existing spare cap
is not `ahead` and cannot remain in the pool when its fence completes. Growing it to the next power of two
therefore buys no later reuse. The load asked for 713 MiB (rounded down in the log) and allocated 1,024 MiB;
64 KiB alignment avoids 310–311 MiB of unused temporary capacity. Smaller buffers retain the growth policy,
existing spares are tried first, and the same laid-out payload, pairs and tables are copied once and retained
through the same fence. Ordinary D3D12 buffers need only the next 64 KiB allocation boundary
([API](https://learn.microsoft.com/en-us/windows/win32/api/d3d12/nf-d3d12-id3d12device-getresourceallocationinfo(uint_uint_constd3d12_resource_desc))).
The observed 542 ms allocation includes driver work: it cannot be scaled by byte count to claim a time saved.
At the end the send pool already held only 248 MiB, with 176 MiB peak in flight and no new allocations per
frame. This change targets load-time capacity, not a proven steady-frame or paging cure. It and the label
corrections follow the last authorized game run and require a separate live confirmation before such claims.

Resolving the census's large-allocation stacks against that run's preserved PDB exposed a separate leak in
`flight::register`. Its group holds 74 live 1 MiB event buffers in all 181 snapshots, although `RINGS` can
publish at most 32. `Ring::make` leaked each allocation before the slot CAS; a losing candidate was explicitly
abandoned and retried at the next slot. The two card rings have a different caller and are not part of that
74-allocation group. At least 42 MiB of event-buffer payload therefore had no possible registry owner. This
is retained allocation capacity, not a measurement of resident physical pages or memory the allocator returns
to Windows immediately. The largest 401 MiB allocation belongs to the title's audio allocation contract,
not a cache whose lifetime ended.

`Ring::make` now returns an owning box. Registration turns it into a raw pointer before the CAS and recovers
that box only on failure, when no recorder, thread-local entry or dump reader has received the pointer.
`Ring::drop` frees the separate event buffer with its original allocation layout. Successful registrations
and the two card rings keep their permanent lifetime. The existing recorder test now frees its local ring
after checking the retained events; no eviction, new switch or new reader path was added. This correction
also follows the census and has no measured frame-time or live RAM saving yet.

After the capacity and diagnostic-label changes, the complete workspace passed 1,874 tests with 69 ignored,
serially; clippy for all targets of `victory`, `victory-core`, `victory-gpu` and `victory-hle` passed with
`-D warnings`, and asset policy passed for 512 files. The subsequent ring ownership correction is confined
to the GPU crate; its tests and the final build are checked again below.

After the ring correction, all 924 GPU unit tests passed again (50 ignored, plus three ignored native-memory
probes); the four-package clippy and policy gates passed again. The PGO player build completed in 2 min 20 s.
The reused training profile emitted 52 control-flow mismatch warnings (core 1, shader 1, GPU 50); those
incompatible counts were discarded. This is a successful build, not a warning-free training profile.
The executable and PDB installed in the main checkout's `target/release` match both PGO output copies by
SHA-256; `victory --version` passed and the no-DLSS marker is absent. The prior executable and PDB match the
copies preserved with the census. No additional game run followed the capacity, label and ring corrections.
Paging, the base-frame target and the internal Streamline skip remain open; the latest census's eight WARN
lines reconcile exactly with the offline ledger (six performance drops and two Streamline events).

## stutter-confirm-1204-2025: full-card texture order and the remaining frame tail (4/12)

The player's previous eleven-minute run ended in `DXGI_ERROR_DEVICE_REMOVED` (`0x887A0005`), with two
completed frames of 1,556 and 890 ms, 0.4-0.9 GiB of free RAM in several windows, and 5,130 passes
whose texture queue found no card room. The device-removed data named neither a stopped command nor a
fault address. Streamline's lost-device lines followed the host's removal report; their cause is not
established. The reported `VICTORY_RELAY=1` was a fixed string in the removal message, while the actual
recorded configuration was relay stage 2; `host.rs` now prints that stage and no longer calls the card
idle merely because the submitting CPU thread is between submissions.

With `VICTORY_TEXTURE_FIRST_UPLOAD=1`, the bindless texture pass placed first uploads before rechecks
even after `resource::room` refused new textures. A pass stops after its bounded refusals or time, so
new textures it cannot allocate could delay reuploads of textures already on the card (including a
material the title changed). `draw.rs` now uses first-upload priority only while `room` is true;
otherwise the queue's existing recheck order and reupload-without-new-VRAM rule apply. This changes
the order only and allocates no additional card memory. It does not identify or correct the night
scene's indirect-light pass, and a later frame may still find `room` true with `blocks_room` false
and have only holes for new textures. That edge remains unmeasured.

The independent RAM census attributed 3,934 MiB of the 4,897 MiB "other untracked private" class
directly to title-requested `XMemVirtualAllocWork` regions; the ledger accounted for a further
596 MiB of the same class without a sampled allocation call. The eight private 1-GiB reservation
chunks (5,159 MiB committed, 4,392 MiB valid at the last census) have no allocation creator stack.
No safe large retention cut follows from those totals; virtual commitment is not physical RAM.

The single subsequent confirmation used the installed PGO build, an isolated save, Series X at
1440p, DLSS Performance, and Streamline frame generation 2x. The 600-second measured window
(`profile/stutter-confirm-1204-2025`, 19,696 frames) had p50 29.7 ms (33.7 base fps), p95
40.0 ms, p99 45.8 ms and max 205.7 ms. One world frame exceeded 100 ms, none 250 ms;
completed freeze count and device removals were both zero. Average system available RAM was
1,988 MiB and disk page-ins averaged 2,575.8/s; at the end the process held 21.5 GB in its
working set and the card used 9.1 GB dedicated plus 3.8 GB shared. The only recorded warning
kinds were 22 performance drops and two periodic summaries, with no card-room or Streamline
warnings. The source of the night character's darkness is not proved by its single backlit screenshot.

This is **not an A/B win**: the old run used a different executable and not a controlled identical
scene, the no-card-room path was not encountered in the confirmation, and its time limit ended
before the earlier run's time of removal. The p95 16.7 ms target and brief stutters remain open;
the 22 performance-drop warnings were not suppressed. Gates: serial workspace tests, targeted
and all-feature Clippy, asset policy for 512 files, and PGO build passed. The PGO compiler rejected
outdated training counts for 54 functions (core 1, shader 1, GPU 52); this is not a warning-free
training profile. The installed executable and PDB were hash-matched, with the preceding pair
preserved outside the tree.

## Player crash, black-skinned characters and blocky fog (4/12, 21:27 local)

The player's later, longer run (archived outside the tree in
`issues/gpu-crash-2026-12-04-2127`) showed faces and skin almost black in
daylight/dusk scenes while pale hair and white clothing retained colour. The
player also reported square-looking pixels in distant fog, although interior
light improved somewhat. These are *visual observations*, not a diagnosis of
the shaders or textures: the run has no `frame.bin` at those pixels. With the
structure builder off, the diffuse stand-in has no rays' indirect light to
use in dark areas; its `VICTORY_AMBIENT_BACK` bound is a multiple of local
radiance, which can itself be zero. Separately, some new texture uploads were
blocked by card admission and four host graphics pipelines were refused. A
pixel replay of skin, hair, clothes and fog, checking the G-buffer and the
volumetric/reconstruction writers, is needed before changing any of them.
The stand-in's half-row gather and the title's froxel passes are plausible
places to inspect for square-looking fog, not proven causes; no quality or
resolution setting was lowered.

The first reported device failure was an async Streamline present at
21:27:40.354 local (`DXGI_ERROR_DEVICE_REMOVED`, `0x887A0005`); the host
observed it about 1.4 ms later. The DRED data says device state unknown,
without a page-fault address or command breadcrumbs, and the Windows event
logs contain no matching driver reset. Therefore it does not identify the
GPU command or attribute the removal to frame generation. The flight
recorded a 2x Streamline frame-generation setting, 9,491 of 10,848 MiB of
dedicated card budget in use and 7,750 MiB of shared memory in use. The
last texture warning counted 5,808 *passes* without room (not that many
textures); the run also reported a completed 657 ms frame. The offline WARN
ledger classified 78 performance drops, 19 card-room notices, 43 missing
depth tags, 43 missing motion-vector tags, four pipeline creation refusals
(`E_INVALIDARG`) and their four dropped draws, plus earlier skipped presents.
None of these live WARNs was suppressed or established as the crash's root.

Code inspection found that `VICTORY_CARD_ACCOUNTING` was described as
off by default but its `is_none_or(v != "0")` test ran the expensive
descriptor enumeration unless explicitly turned off. The corrected
opt-in test `is_some_and(v == "1")` avoids that enumeration in normal play;
this is a source-level CPU work removal, with no measured frame-time gain.
The no-room warning now includes `room_terms_mb` (budget, use, holes, kept
buffers, kept targets, admission line) so a later run can distinguish
reserved room from actual physical use without another full slot scan.

An offline examination of the four refused vertex/pixel combinations also
found a *diagnostic tool* fault, not a confirmed runtime shader fault:
`victory translate`'s resource census indexed the program's root layout
with the sentinel for a computed memory address. With the player's exact
shader switches and just those eight archived containers, the original
quick/release tool panicked in `tally_resources`; checking whether the
parameter is an actual layout entry fixes this. The tool then completed
without panicking: four pixel programs emitted validated DXIL, while four
vertex programs still failed emission with a descriptor outside the heaps.
That standalone failure does not yet explain the driver's live PSO refusal,
nor show a connection to character shading. Shader containers and diagnostic
logs remain outside the repository.

For the next diagnostic run, `VICTORY_D3D12_DRED=light` is now accepted
explicitly by release builds, rather than silently falling back to page-fault
data without breadcrumbs. It requests automatic operation counters and disables
breadcrumb context strings when the runtime supports the corresponding DRED
settings interface; list names are still set once. This does **not** correct
device removal and is intentionally not a launch default because breadcrumbs
may add command overhead. A synthetic six-case switch test passed in both
ordinary and diagnostics builds; a stopped GPU command is not yet available
from the player's saved dump. None of the runtime rendering warnings above
was reclassified as benign merely to make a clean log.

Integration gates passed: the serial locked workspace test suite (including
924 GPU tests passed, 50 ignored), the six-case DRED switch test in both
ordinary and diagnostics GPU builds, `cargo clippy` for the changed packages
with `-D warnings`, GPU all-features Clippy and the asset policy (512 files).
The PGO release completed and its executable/PDB were installed in the main
checkout after matching SHA-256 against the build outputs; the preceding
pair was backed up outside Git. The reused training data reported 56 GPU
control-flow hash mismatches, whose counts the compiler discarded. No new
game run or frame-record replay was made for these changes. The 60-fps,
stutter-free, accurate-night-lighting and zero-crash targets remain open.

Follow-up offline lifetime check, same date: the default `Pool::reclaim`
condition permits a returned placed-resource piece to become free after
`REST` (2,500 ms) even when its `after` submission number is greater than
`host::buried`. A synthetic regression first failed with `after=100`,
`buried=99`, `now=REST`: the piece left the resting queue before that
boundary. `VICTORY_POOL_FENCE_STRICT=1` now gates an alternate condition
requiring `after <= buried` for submission-bound pieces, leaving `ONLY_REST`
pieces on their original timer. The two modes are tested separately, and
the default is unchanged. A longer GPU stand can keep more memory retained
in strict mode, especially with the queue's front-first reclamation; no live
pressure measurement or device-loss reproduction exists for this switch.
It is a concrete allocator safety-policy risk, not a demonstrated root cause
of either crash or proof that the driver's GPU ever read a reused address.
The previously installed PGO executable was left untouched; this new opt-in
switch exists in source and tested code, not yet in that installed executable.

## Player p99 and stutter audit (4/12, offline follow-up; no new game run)

The previously recorded 600-second world window in
`profile/stutter-confirm-1204-2025` has 19,696 base-frame intervals:
p50 29.7 ms, p95 40.0 ms, p99 45.8 ms, max 205.7 ms. The panel used
Streamline frame generation 2x, so these frame intervals must not be
presented as the displayed/generated frame percentile. At the time of
this offline audit, no game log after the PGO installation at 21:47 local
was available; the subsequent native confirmation is recorded below.

An offline comparison matched each five-second frame-time line to the
nearest one-second system paging sample. Under 500 page-ins/s, 10,831
frames had p99 44.7 ms and 0.3% over 50 ms; above 5,000 page-ins/s,
2,772 frames had p99 53.0 ms and 1.2% over 50 ms. When system available
RAM was under 1 GiB, 884 frames had p99 57.8 ms; with 2 to 4 GiB
available, 9,135 frames had p99 43.8 ms. These are **correlations**:
scene work and memory pressure change together, and they are not
on/off measurements of any switch or a predicted speedup.

In the subsequent archived WARN-only run, 78 `E-GPU-PERF-DROP` lines
classify as 37 paging, 27 `translating a list's calls` and 14 pipeline
waits. The mean reported *window p95* in those categories is 55.4,
46.3 and 57.6 ms respectively; it is not the run's p99. The 657 ms
completed-frame freeze also included 555 ms in `refresh: copying changed
pages` and occurred with little available RAM, but reported only one
process hard fault in that freeze, so attributing the entire freeze to
disk paging would be wrong. The current launchers already use the
lean first-send memory and spare-pool limits; the tail has no justified
single-knob memory fix in these logs.

To make the next player's WARN-only log diagnostically useful,
`frames.rs::percentiles` now includes p99 in the same five-second window
sort that already computes p50, p95 and max, and `E-GPU-PERF-DROP` adds
`p99` to its existing line. The warning threshold, cause classification
and grouping remain p95-based and unchanged. A run of multiple windows
reports the worst *window p99*, not a p99 for all frames in the run.
The six frame-counter tests, GPU Clippy with ordinary and all-feature
targets, and asset policy (512 files) passed. This changes logging only;
there is **no demonstrated p99 improvement**, and no gameplay was run as
part of that audit; no newly installed PGO build contains that logging.
A controlled
native-60, frame-generation-off capture with actual presented intervals,
RAM paging and pipeline waits is needed before crediting a speedup.

Independent offline reviews ruled out a speculative present/pipeline fix:
the captured deadline counters show zero tick holds across 19,611
presents, so moving the deadline or adding spin has no opportunity in
that window. The archived crash's 23 printed pipeline-wait details total
1,866 ms of **thread wait time**, not frame elapsed time (largest one is
296 ms summed across threads over five seconds). The logger retains the
detail of the worst-p95 window per cause and pipeline waits under 20 ms
are not listed, so neither total describes all stalls. The pipeline
queue already promotes requested work, and its current cache/warm state
cannot prove that rebuilding or rescheduling one of these PSOs is
avoidable. No runtime scheduling or resource-budget patch was made.

## Native-60 p99 gameplay confirmation on installed PGO (4/12, 22:16-22:19 local)

The owner explicitly authorized one measurement. A first capture attempt
did not launch the executable because `MSYS2_ARG_CONV_EXCL=*` inhibited
Git Bash's conversion of `cmd //c`; a command-only preflight proved the
issue. Its misleading preload marker was archived, the invocation fixed,
and one real gameplay run succeeded. The corrected folder is
`D:/VIctory-data/profile/p99-native-pgo-1204-corrected-1204-2212`.
It holds `game.log`, `report.md`, `paging.csv`, `gpu.txt`, `mem.txt`,
`screen.png`, `errors.json` and `p99-analysis.json`, outside Git.

The exact installed **PGO release** (SHA-256
`2CB6AB25B82434DBB660BCA410CD48A83F9F075DBC11543357D6A8D2E840AE65`)
was copied byte-for-byte into a separate release snapshot to let the
capturer run that known player build. Its file timestamp was advanced
for `capture.sh`'s source-newer preflight; the snapshot's manifest
explicitly says the source's later `frames.rs` p99-WARN and allocator
opt-in are **not** in the binary. No code was rebuilt or changed during
measurement. `VICTORY_DATA_DIR` was isolated, with a copy of the saves
and storage (the originals were not moved or modified). Config:
Series X, native 1440p, DLSS Performance through Streamline
(`VICTORY_DLSS=1`), `VICTORY_FRAME_GEN=0`, `VICTORY_FRAMEGEN=0`,
`VICTORY_FRAMEGEN_X=0`, `VICTORY_FRAME_INTERVAL_MS=16.667`, texture
room 80%, no DRED, no ETW/WPR or GPU timing stamps, no memory cleaning,
and no extra runtime code switches. The measurement used `AT=210` and
`MEASURE=180` after the world stabilized. Its intervals are the
layer's **base frames**, not PresentMon's displayed-frame cadence.

7,553 frames in 180 s: **p50 23.4 ms (42.7 fps), p95 34.9 ms,
p99 42.4 ms, p99.9 61.5 ms**, max 101.4 ms. Of the frames, 6,784
(89.82%) exceeded the 16.667 ms native-60 target, 534 (7.07%)
exceeded 33.333 ms, 19 (0.25%) exceeded 50 ms and one exceeded
100 ms. The frame cadence changed by a median 6.1 ms between adjacent
intervals (p95 absolute change 22.1 ms). **Zero recorded freezes and
zero device removals** in this run, but that does not establish the
reason for earlier crashes. The first half's p99 was 39.9 ms, the
second half's 45.8 ms (p95 33.5 -> 36.5 ms); the long tail grew.

The PC's 177 one-second paging samples averaged 4,216 pages read/s
and 5,123 MiB available RAM, with a 2,932 MiB minimum; first half
averaged 2,317 pages/s with 5,536 MiB free, second half 6,093 pages/s
with 4,715 MiB free. Matching each five-second frame-time group to an
approximate nearby system paging sample gave p99 40.0-40.4 ms for
groups below 2,000 pages/s, against 49.0 ms above 5,000 pages/s.
The timestamp resolution, system-wide (not process-specific) paging,
scene differences and concurrent PSO work make this **association**, not
proof that paging caused the p99 regression or a speedup estimate.
The process ended with 20.6 GiB working set (10.5 GiB private), 23.0
GiB commit, 8.1 GiB local VRAM and 3.4 GiB shared GPU memory. NVIDIA
dmon averaged 95.4% SM usage and 113.7 W, but without card timestamps
this does not distinguish a CPU- or GPU-limited frame.

The 17 `E-GPU-PERF-DROP` lines summarize 10 paging, five translating
the title's list calls and two pipeline waits (52 and 72 ms total
thread waits in their windows, zero draws dropped by those two waits).
Four graphics PSOs were refused with `E_INVALIDARG` during startup,
and three Streamline events were logged, including one about a missing
`presentCommon()` observation; they remain unresolved correctness
warnings, despite no crash. About 95 dropped draws per frame appeared
in the release's separate draw counter at the window median; do not
automatically equate them to the four refused PSOs without further
attribution. The earlier 600-second 2x-FG capture (p99 45.8 ms) was a
different length, build/settings and pressure regime, so this 42.4
ms p99 is **not an A/B win** and cannot be credited to a code change.
The 16.7 ms native p95 and low-stutter goals are still open.

## Native p99 / RAM ownership audit (4/12, offline follow-up; no new gameplay)

Sources: **raw** `p99-native-pgo-1204-corrected-1204-2212` FG-off
capture; `warnings-memory-221322-1204-1913` census; allocation/fence
code. The census is **another executable and scene**, not a measurement
of the current PGO's reclaimable RAM. No runtime or graphics change.

7,553 frames: p50/p95/p99/p99.9 **23.4/34.9/42.4/61.5 ms**,
max 101.4; 6,784 (89.82%) >16.667 ms, 534 >33.333,
19 >50 and one >100. First/last 90 s: p99 **39.9/45.8 ms**,
1/18 frames >50, PC pages input/s **2,317/6,093**, free RAM
**5,536/4,715 MiB**; last 30 s p99 50.2, 12 >50.
Across 36 five-second windows Pearson(paging,p99)=+0.702
(+0.585 removing time trend). **Correlation, not causation**:
scene, work and pooled allocations change; PDH counts the whole PC.

`E-GPU-PERF-DROP.hard_faults` is the **process's**
`SystemProcessInformation.HardFaultCount` (`freeze.rs::look`);
`disk_pages_read` counts the whole PC. The 101.4 ms window had
3,340 process faults; another had 6,364 **plus** a 72 ms PSO wait.
WARN timestamps lag/aggregate 5 s windows; summed thread phases
are not per-frame time. Of 17 grouped WARNs: ten paging,
five list translation, two PSO (52/72 ms aggregate thread waits).
Cause priority is heuristic. NVIDIA dmon's 95.4% SM is not
GPU-busy time per frame; no GPU/DXGI timestamps were captured.

### Ownership and reclaim budget

At run end: **20.61 GiB working set**, 10.46 GiB private WS,
23.03 GiB process private commit, GPU dedicated 8.15 GiB and
shared 3.39 GiB. **Do not add them** (BAR/mapped aliases).
PC: RAM free average/min 5,123/2,932 MiB; system commit
44.1-45.8 GiB of a 50.9 GiB initial limit.

| Candidate | Prior census / source | Safe gain proven now |
| --- | --- | --- |
| Title sections | 447; 6,653 MiB owned **and shown**; zero freed/unshown; section sizing 1/4/16 MiB does not help | **0 MiB** |
| STAGING + STAGING_LASTING | `Pool::sized(2,8MiB)` each, max 16 MiB empty each | **0 MiB** from `POOL_SPARES_LEAN` |
| MAPPED copy pool | `Pool::sized(16,8MiB)`, max 128 MiB empty | **0 MiB** from `POOL_SPARES_LEAN` |
| Two-sided shadows | 864 MiB, 160 MiB without hooked reads; `send::take` has unhooked reads | **0 MiB** safe discard proven |
| BAR windows | 2,297 MiB GPU mappings; host GPU use not a host RAM leak | **0 MiB** host RAM proven |
| Pipelines | 4,076, 2,259 idle >60 s, none >300 s; 5,159 MiB ambiguous reservations | **0 MiB** safe eviction proven |
| Upload/slots/send | Previous `memcut3` saved memory; `STAGING_DROP_UPLOAD`, `SWEEP_SLOT_BUFFERS`, lean send already on | **No new measured gain** |

The `POOL_SPARES_LEAN` comments describe a 32 MiB per-staging
pool cap versus hundreds of MiB without the switch, but
`STAGING_KEPT=2` at construction makes that larger number
unreachable. At 8 MiB blocks the total **maximum empty-spare
capacity** of these three PC pools is 16+16+128 = **160 MiB**,
not a measured 160 MiB currently unused; under memory pressure
their target cap is 8+8+64 = **80 MiB**. This is a correction
to the *attribution* of the earlier bundled memory savings,
**not** a reason to disable the current useful `STAGING_DROP_UPLOAD`
and `SWEEP_SLOT_BUFFERS` switches.

There is also a potentially misleading counter: `texture::STAGED[1]`
adds each texture's original upload size when the `Staging`
metadata is created and subtracts it **only when that metadata
is dropped**. With `STAGING_DROP_UPLOAD=1`, `let_go_idle`
can call `last.upload.take()` after two idle seconds while
keeping the `Staging` alive. Consequently
`texture::live_staging_bytes()` is **not** a current
resident-upload-buffer measurement. The speculative heap pass
uses this value in `residency::prefetch_limit`, which on a
<=32 GiB PC caps its normal byte budget at 64 MiB when
the logical count reaches 1 GiB. This is a demonstrable
counter/metric mismatch in the source; **whether it crossed
1 GiB, throttled this captured run, or hurt p99 is unknown**:
the player's release log lacks the live/physical staging
counter pair and the cap-hit count. Changing the threshold
without those numbers may grow upload RAM and worsen paging
or texture stalls. A future **diagnostic** `texture::memory()`
logical-occupied vs `pool::memory()` committed/held,
`HEAP_TEXTURE_FIRST[2]` cap-hit count, and
`STAGING_DROP_UPLOAD` released-byte count can establish
the false-positive rate before considering any patch.

`residency.rs` already samples physical and commit headroom;
pressure enters at physical <=3 GiB or commit headroom <=4 GiB
and clears only at >=5/6 GiB. `host::sweep_part` already asks
the pools and idle shadow/staging/texture owners to release
their eligible holdings each second; `Pool::reclaim` frees
**whole empty blocks only**, after its 2.5 s rest or
completed/buried submission rule. Shortening the rest or
retirement lag without a complete GPU lifetime proof risks
use-after-free/device removal; keeping it longer increases
pressure. Swapping GPU-hot buffers into system RAM was
previously slower, not a safe RAM optimization.

### Missing decisive evidence and the single next measurement

No recovered MiB or reduced p99 can honestly be credited to
this audit: **0 MiB proven safe to reclaim, 0 ms measured gain**.
Even the groups with low page-in activity have p99 around
40 ms; a memory-only fix is not shown to reach 16.667 ms.
To choose an actual candidate, the **minimum additional
observation** is simultaneous process hard-fault address +
stack, live allocation attribution (`MEM_CENSUS`,
`RAM_LEDGER` and `vmscan.py`) and per-frame CPU
list/GPU busy timestamps, in a controlled world window
with the same Series X / 1440p / DLSS Performance / FG-off
settings and a save copy. The census walks can perturb
frame time: use their run for ownership, not as the PGO
performance arm. Only after that identifies a specific
recoverable owner should an exact fence-safe switch/patch
get a same-scene A/B with adequate pairs, independent
p95/p99 and visual/stability checks.

The installed `wpr`, `wpa`, `xperf` and the repository's
`scripts/capture/cpu.wprp` were checked. The current WPRP
samples CPU and ready/switch times, but **not HardFault**;
there is no ETL for the above native capture. An offline,
no-game trial WPRP with HardFault keyword/stackwalk was
placed in `D:/VIctory-data/profile/ram-p99-hardfault-offline-1204`,
but `wpr -start` failed with `0xc5585011` (medium-integrity
session lacks privilege to profile system performance).
`wpr -status` confirmed no trace was left running. The
trial therefore **did not validate the trace definition**.
An elevated preflight plus owner authorization for a
subsequent in-game capture are prerequisites. No game was
started, no release changed, and nothing was committed
or pushed by this follow-up.

The subsequent 04/12 QUICK/PGO 60 s comparison was **not controlled**:
the player reported gameplay during the PGO window (weapon wheel visible),
and builds/scenes differed. No FPS gain or regression is proven; see
[native-frame-followup-2026-12-04.md](native-frame-followup-2026-12-04.md).

See [the exact-preset FG2 measurement](native-fg2-baseline-2026-12-05.md) for the authorized 5/12 capture, limits, and follow-up gates.

## Series X full-detail native-frame capture (2026-12-06; no frame generation)

The player authorized a launcher run to test the current overnight fixes and
asked for **60 native FPS at p95 <=16.667 ms without stutter**, keeping Series X
and full visual fidelity. This is a **new baseline, not a verified
optimization**. A release/PGO build with DLSS SDK was installed with the
preceding binary/PDB backed up outside Git. The process log confirms Series X,
1440p output, DLSS Performance/preset M, LOD scale 1, frame generation OFF,
16.667 ms target, and the temporary allocator checker OFF. The WPF player's
stored settings were not modified. The window was foreground at measurement
start, but continuous foreground focus was not proved.

**Methodological fault found after capture:** unlike the WPF panel, the
standalone test launcher originally failed to request
`VICTORY_STREAMLINE_PRESENT=1` with Streamline DLSS ON and FG OFF.
The SDK emitted a real `presentCommon() was not observed` ERROR: its
present hook therefore did not run for frame bookkeeping/retired-resource
cleanup. This first run is valuable diagnostic evidence, but it is **not
a definitive reference for a correctly integrated DLSS-only launch**.
The private standalone scripts were corrected to set the switch; a
second native-DLSS capture is documented below.

The one-minute stable-gameplay window passed the gate for consecutive world
samples (>1,000 draws/frame). **2,172 exact QPC frame intervals** gave p50
27.3 ms, **p95 37.9 ms**, p99 44.9 ms, p99.9 63.2 ms, and max 248.1 ms.
2,089/2,172 intervals (96.2%) exceeded 16.667 ms, 61 exceeded 40 ms and
one exceeded 100 ms. There was no crash or device removal, but native 60 FPS
at p95 and stutter-free presentation were **not achieved**. Scenes and
settings differ from the previous FG2/LOD 0.75 measurement: do not interpret
their numerical p95 difference as a causal performance gain.

An elevated 17.042 s CPU/GPU ETW trace from the final measurement window
has **zero lost events/buffers**. The title process accumulated 216.48 CPU
seconds on an 8-core/16-thread PC (~12.7 logical CPUs occupied on average),
and 2,230 hard faults covering 40.3 MiB. The sampled profile places
substantial CPU work in the title image, the layer, the NVIDIA driver compiler
module and the Windows kernel; module attribution is **not** proof that the
compiler recompiled each frame. Mean system Pages Input/sec was ~4,082,
peaking ~33,152; minimum available RAM was 420 MiB. NVIDIA SM utilization
averaged ~90% over untimestamped 1 Hz samples. The post-window snapshot was
about 21.4 GiB process working set, 12.4 GiB private working set, 25.1 GiB
commit, 7.9 GiB dedicated GPU and 3.8 GiB shared GPU mapping: these overlap
and **must not be summed**.

The ETW has 495 DXGI Present API entries in its matching process. Their
494 intercall intervals had p50 28.25 ms, p95 41.58 ms and p99 55.75 ms;
the Present API call itself had p95 ~0.42 ms. The separate PresentMon v2
helper exited 0 but wrote **no CSV**; neither DXGI intercall times nor QPC
internal frames establish actual scanout/displayed-frame p95. ETW-sampled
subwindow QPC p95 was ~38.3 ms versus ~38.0 ms before ETW, in slightly
different scene windows, not a controlled estimate of profiler overhead.
No GPU per-command timestamps were captured in release, so the 90% SM load
and flight card spans cannot yet identify a dispensable shader/pass.

The frame's first-scene PSO wait fix was found to be **diagnostically
incomplete**: a worker finishing with `Some(None)` was called
`made=yes` and could silently lose the draw without a scene warning.
`pipeline/make.rs` now categorizes Ready/Refused/Failed/Pending and logs a
reason when a scene/compute producer remains unavailable; a synthetic
regression passed. This is a correctness-of-reporting fix, **0 ms/FPS gain
demonstrated**. The visual screenshot in this particular scene shows skin
with colour but does not reproduce the player's reported nocturnal black
skin. Its pixel producer is still unknown without a diagnostic frame/replay.

The offline flight recorder is **not** an exact GPU occupancy measurement.
In the stable 240–265 s window (~866 frames), it attributes roughly 30.90
ms/frame to direct-queue title lists/layer work and 1.61 ms to title compute
(`VICTORY_ASYNC_COMPUTE=off` put compute on DIRECT). But these are sampled
GPU-stamp **windows**, not proven serialized execution: in one segment
their sum plus alleged idle time was *larger* than wall time between
presents. The flight samples one in four frames, resolves stamps later and
starts some windows at estimated CPU times. In particular, the ~5.45
ms/frame labelled layer sends can include queue waits because
`VICTORY_FLIGHT_SEND_START=1` was absent. ETW DMA timestamps covered only
the paging/auxiliary engine, not 3D execution. Therefore **32.5 ms is not
a legitimate GPU-busy lower bound**, and there is no valid identical-scene
per-pass GPU timing or candidate with a demonstrated 15+ ms improvement
while preserving all pixels.

An older separately recorded frame was replayed offline with three detailed
GPU timing loops under the current diagnostic executable, giving median
17.79 ms on the card and the **same rendered picture bytes** as its recorded
frame. It is not the above full-quality scene or an in-game performance
comparison: detailed per-command timestamps add overhead, the recorded
submissions omit another queue, and this older image has different work.
Measured command categories there were 4.76 ms dispatches, 2.87 ms indirect
mesh, 2.83 ms indirect dispatches, 1.95 ms draws, 0.39 ms layer argument
clamps, 0.37 ms layer hash/compare passes, and 0.44 ms barriers. This
provides no evidence for a safe 15+ ms removal. Loading 1,282 captured
pipelines before the replay took ~93.9 s offline; that initial setup is
**not** measured per-gameplay-frame pipeline creation.

The performance re-review rejected speculative ports: upstream GPU-owned
heapfeed/WC-ring paths require producer write and lifetime hooks not present
here (17 coordinated event hooks in upstream), and prior GPU/CPU memory
shortcuts caused missing geometry, black interiors or stutters. Existing
pools already trim whole empty blocks only after safe retirement under
memory pressure; the current trace did not prove >=1 GiB reclaimable.
No hotpath optimization or p95 reduction is claimed by this run. The next
actionable investigation is to correlate a **full-quality recorded GPU frame
with per-pass timestamps** and owner-attributed hard-fault stacks, then
implement a fence-safe reduction with an identical-scene A/B and a visual
check. Never trade away scene passes or textures to make the number.

## Corrected Streamline DLSS-only capture (2026-12-06; full-detail native p95)

The first controlled launcher had accidentally omitted
`VICTORY_STREAMLINE_PRESENT=1` after overriding the saved panel's FG2
setting to FG0. The WPF panel already sets this flag for DLSS alone; the
separate capture/player scripts now do too. Without the swap-chain proxy,
the Streamline SDK logged `presentCommon() was not observed` and warned
that per-frame bookkeeping and retired-resource cleanup do not run. A
second real run used the **same PGO executable** and requested Series X,
1440p output, DLSS Performance/preset M, LOD 1.0, FG0, native frame cap
16.667 ms and Streamline present proxy. Its log had **zero ERRORs**, with
only the expected unused Frame Generation plugin warning; crash/device
removal: none.

**2,700 bracketed QPC frame intervals** in verified world gameplay:
**p50 21.5 ms**, **p95 32.5 ms**, p99 40.4 ms, p99.9 46.5 ms,
max 136.6 ms; 2,348/2,700 (87.0%) exceed 16.667 ms, 29 exceed 40 ms,
one exceeds 50 ms and one exceeds 100 ms. The 12 five-second samples
have median 46.5 FPS (36.0–51.1). No >250 ms completed-frame freeze or
device removal, but **the native p95 remains 15.83 ms above the goal**.

NVIDIA SM utilization averaged 95.7% in untimestamped 1 Hz full-run
samples; this cannot identify card-pass cost. Mean Pages Input/sec was
1,767, and minimum available RAM was 573 MiB. A subsequent snapshot
showed ~21.6 GiB working set, 12.2 GiB private, 24.7 GiB commit,
7.8 GiB dedicated GPU and 3.9 GiB shared GPU mapping (overlapping,
not additive).

The 17.081 s elevated ETW trace again had **zero lost events/buffers**.
The title process used 192.82 CPU-seconds (~11.29 logical cores on a
16-thread PC) and incurred 1,038 hard faults covering ~15.54 MiB. The
NVIDIA driver compiler module had 0.40 CPU-seconds in this second
trace versus 36.57 in the previous trace (0.15% versus 13.41% of
machine-profile samples). This large difference is consistent with
shader/driver-cache warming or asynchronous work completing between
runs. **It is not evidence that the Streamline present hook saved
36 seconds of CPU or 5.4 ms/frame**: the scene, warmed state and hook
differed; there was no controlled in-run A/B.

The second ETW has 714 DXGI Present API starts (713 intercall intervals)
over 15.487 s: p50 21.62 ms, p95 28.56 ms, p99 31.32 ms; Present
call p95 ~0.35 ms. The separate PresentMon process again returned
`NO_CSV`, so actual monitor-scanout/displayed-frame p95 remains
**unmeasured**. Neither DXGI API cadence nor the layer's QPC measure
is silently relabelled scanout. No live black-skin pixel was recorded
in this new camera path, so the player's visual issue also remains open.

**Verdict:** this is the correctly configured native-DLSS baseline,
not a successful 60-FPS optimization. The first-to-second raw QPC p95
decrease (37.9 to 32.5 ms) is **not causally attributable** to one
change. New performance patches require actual GPU-engine/pass timing
(`VICTORY_FLIGHT_SEND_START=1` and per-stage flight INFO or
`VICTORY_GPU_TIMING_LITE` on a separate diagnostic run), owner-attributed
RAM/fault lifetimes, and an identical-scene quality and no-TDR check.

## Streamline present proxy across launchers (2026-12-06; offline correctness fix)

The corrected native-DLSS capture required `VICTORY_STREAMLINE_PRESENT=1` so
Streamline could observe Present and release retired DLSS resources. The WPF
panel already supplied it, but the shared `play-defaults.txt` launch paths did
not. The shared defaults now supply it for `Play-VIctory.cmd`, `victory play`
and `play-foxhound.ps1`. The separate `play.ps1` supplies it when `-More`
enables Streamline DLSS, unless the caller explicitly sets the flag. In the
runtime, this path is used only when DLSS is ready and the Frame Generation
factory has not already proxied the swap chain. A synthetic launcher test
proves DLSS with FG unprepared defaults to the present hook and accepts `=0`.
The installed PGO release's `upscaler-check --present` on the RTX 4070 SUPER,
2560x1440, DLSS Performance preset M, verified **120** stand-in DLSS calls and
presents through Streamline's swap-chain proxy, with a clean device and
`slShutdown: ok (0)`. This is an SDK stand-in, not title gameplay or a frame
benchmark. The change has no measured FPS improvement or live visual confirmation.

## Queue suspend and stale pipeline-front correction (2026-12-07 follow-up)

LARP `e428eb9` queue suspend/resume ABI was ported into `queue.rs`, using
existing `host::settle_for_present()` for GPU completion; synthetic
old/new vtable tests passed. This fixes a missing method at suspension,
not a measured frame-time win. Separately, `pipeline/make.rs` excludes
already completed queued pipelines from the optional `WAIT_ONCE` front
backlog age and refreshes the hint after synchronous completion. Before,
a stale completed head could cause an unrelated newly requested material
draw to skip its first wait. A production failure/recovery test passed.
No default queue scheduling, fence or compute wait timeout changed.

The prior 0233 game capture terminated at the known title watchdog before
qualified gameplay, so it does not supply a new base p95. Four compute
pipeline waits reached the 10-second cap with `Pending` status, which
does not prove that the worker was compiling, nor that the fatal title
thread depended on it. DirectStorage measured retained-call p95 of
0/23/17 us for lock/submit/wake, with 145 lost events in another batch;
no material exclusive p95 cost or lock-change GO was established.

Static gates passed: workspace Clippy `-D warnings`, policy (604 files),
diff check and quick build. Parallel workspace Rust tests remain **not
green** (GPU 1,023 passed, 3 failed, 50 ignored in this follow-up), but
each failure passed alone and the bounded serial GPU suite passed
1,026 / 0 / 50 ignored. Test shared-state interference is consistent
with the evidence but not yet proven as the sole cause. The two prior
intermittent test oracles were made scheduler-independent without changing
production claims/dirty tracking semantics.

The eight native private 1-GiB reservations still lack proven allocator
ownership and GPU-reader/fence lifetimes. Bounded pager, send, staging
and upload triage found **0 MiB safely reclaimable**, not a 10-GiB saving.
Latest qualified base p95 stays 47.9 ms in capture 0214, versus the
16.667-ms target; displayed scanout remains unmeasured. **IN_PROGRESS.**
The next high-impact causal priority is per-Pending worker lifecycle,
queue-to-build handoff and title heartbeat correlation before another
potentially crashing controlled run.

## Qualified native-base gameplay and integrated opt-in ports (2026-12-07, 0305)

The latest integrated quick build adds three production changes without
modifying renderer fidelity, GPU fences, watchdog thresholds or protected
player binaries. `pipeline/make.rs:1019-1053` now invokes the existing
extra-worker starvation notification for still-Pending scene/compute
requests after 100ms. The LARP `1b3a83d` `texture_at` per-thread cache
was adapted in `resource.rs:4195-4320` as `VICTORY_TEXTURE_AT_CACHE=1`
(default OFF; 16,384 successful canonical lookups per thread, no cached
failure, identical registry and diagnostics fallback). Finally,
`mips.rs:1626-1713,2723-2763` introduces opt-in
`VICTORY_MIPS_UNSENT_REAP=1` (default OFF) to retire completed upload
COM holders after the exact existing submission-fence predicate, with
the COM object deferred outside the MIPS mutex. A CPU `level_image`
reader still uses the upload until its GPU submission finishes, then
switches to the card copy. The retirement scans are bounded at 64 slots
per submission. None of these patches proves an exclusive frame-time
win or returns physical memory merely by releasing a reference.

Current targeted tests (compute two-waiter refusal/recovery, placed
texture fast-path and real WARP identity, MIPS fence/idempotence,
failure/CPU fallback, COM-drop lock and handle generation) passed.
`cargo test --workspace --locked` completed green, including
**1,032/0/50 GPU** passed/failed/ignored and **248/0/3 HLE**;
the previously observed three parallel journal/watch failures did not
recur in this single run, and their inter-test interference remains a
bounded concern. Clippy workspace `-D warnings`, asset policy
(604 files), diff-check and quick build passed. This includes a test-
only Clippy cleanup in `resource.rs`.

One new authorized, exclusive, draw-gated quick-run confirmation,
`native60-integ-reap-cache-1207-1207-0305`, used the *saved panel*
Series X, 2560x1440, DLSS Performance E, LOD 0.3, FG 2x ON,
Reflex Boost, ambient 1.5, frame interval 16.667ms and windowed.
AT=90, MEASURE=60, GAME_MAX_S=175; the gameplay window had a median
4,714 draws/frame. Of **2,363 QPC base-frame intervals** (no batch
fallback), p50 **25.4ms**, p95 **33.2ms**, p99 **37.7ms**, p99.9
**44.2ms**, max **45.9ms**, and **2,274 (96.2%) exceeded 16.667ms**.
0 crash, 0 freezes, no device removal. FG overlay around 79fps is
an SDK count, **not measured displayed/scanout cadence**. A single
daylight screenshot showed no obvious missing geometry, but cannot
verify nighttime skin/fog or full visual fidelity. GPU engine busy
and displayed-frame p95/p99 remain **UNMEASURED**.

The post-window snapshot was working set **16.93GiB**, private
**11.06GiB**, process commit **23.07GiB**, dedicated GPU **8.23GiB**,
shared GPU/PC **2.31GiB** (overlapping measures). In the *same* run,
eight 1-GiB private reservations persisted across two census walks:
**5,749MB committed/5,027MB valid** and one minute later
**5,773MB committed/4,972MB valid**, with **52/128** positive mimalloc
page probes in both. mimalloc v3's possible 1-GiB arena default
does not identify the origin of each reserve, their CPU/GPU readers
or safe decommit. **OS RAM reclaimed = 0MiB demonstrated**.

MIPS eager retirement logged **14,550 cumulative holder references**
retired by the later sample; an early scan counted 410 holders in only
four unique 32-MiB COM buffers. Reference totals and unique identities
within a partial scan **are not physical allocations returned**.
Without matching OFF/ON memory, last-holder and driver-heap receipts,
no ≥512MiB reclaim or paging win is claimed.

This game's startup included a separate paging-heavy 32-42s warning
(1,010 process hard faults; longest interval 1,677ms outside the accepted
window). Its 42-102s warning identified sustained *aggregate*
list-translation work with no pipeline waited for in that warning;
two Streamline out-of-order-frame warnings and one queued memory-wait
warning remain open. Three flight dumps permitted anchor-checked
`flight_qpc_join.py` joins of 10,182 / 7,571 / 10,011 same-frame
submit spans, with 3,624 / 5,954 / 3,706 unanchored/censored spans.
Retained `submit: refreshes ahead of writes` spans had p95
2.43 / 2.49 / 2.35ms and write-watch asks 0.86 / 0.86 / 0.82ms.
These are **per-thread spans**, neither cross-thread additive nor
exclusive base-frame critical-path cost; card GPU busy was not measured.

Although the new **33.2ms p95** is numerically below 0214's 47.9ms
and 0145's 40.6ms, scenes, windows, start state and opt-in overhead
were not matched: **NO causal A/B improvement is established**.
Highest-priority next work is a bounded causal list translation/submit
refresh and GPU-busy attribution using the existing qualified window,
then an in-run controlled OFF/ON equivalent if a material safe change
is proven. 60 native FPS at base p95 <=16.667ms remains
**IN_PROGRESS**, with no displayed scanout acceptance.

## Anchored 0305 wall union and independent functional ports (2026-12-07 follow-up)

Four genuine QPC/TSC Present marks from the retained 0305 flight at-5
permit strict same-frame joins for selected phases in 192 accepted
base-frame intervals. `translating a list's calls` had 60,733 fully
contained spans, 338 crossing frame boundaries, and 59,295 unanchored
in the censored ring tail. **Cross-thread union wall time** (no
double-counting overlaps) was p50 18.638ms / p95 25.026ms; **summed
parallel CPU activity** was p50 76.004ms / p95 103.186ms. Neither
is proven exclusive, reducible frame latency. The same bounded frame
intervals show `submit: refreshes ahead of writes` union p50 5.397ms /
p95 8.281ms (1,087 spans) and `submit: asking the write watch` union
p50 1.813ms / p95 2.471ms (1,093 spans). They overlap other work and
must not be added or used to justify speculative guard/fence removal.
GPU engine busy and displayed scanout remain UNMEASURED. Startup-only
DirectStorage phase samples from 0233 had no qualified frame window;
no serial mutex culprit or title-watchdog causality was proven.
For the same 192 frames with all four selected phase categories,
Pearson r of each phase's wall union with base-frame interval is
0.741 (list translation), 0.564 (submit refresh), 0.559 (write-watch),
and 0.681 (landing card-memory copies). Shared scene load, pipeline
overlap and retained-tail selection can explain correlation without
exclusive causality; do not infer a millisecond savings from r.

Real LARP upstream commit `bd86052` was adapted into
`victory-gpu/src/pipeline.rs::create_stream`: final BLEND and
SAMPLE_DESC subobjects can omit exactly four trailing alignment bytes,
but truncated data, missing internal padding, unknown kinds and offset
overflow are rejected before reading host graphics or shader fields.
A production-entrypoint test passed including error-to-recovery.

Two earlier after-0305 changes were reviewed: the XMA packet-bit and
frame-walker fast reads passed two bitwise differential tests, including
malformed/short EOF; the `fread` path stages at most 1MiB in TLS scratch,
then notifies and copies only actual bytes into title memory. The
initial chunking lost the CRT's same-`FILE*` per-call ordering: another
thread could interleave its own read or seek between chunks. One
`_lock_file` now covers all chunks with `_fread_nolock` inside and
RAII `_unlock_file`, without holding a GPU kernel-write guard during
the CRT read. Three real CRT/Win32 tests passed for large reads/EOF,
error-to-recovery and two same-stream concurrent 3MiB reads. These
are functional correctness/compatibility changes with no p95 gain yet
measured, and new global gates/quick and any game validation follow.

An explicitly ignored local debug-build XMA microbenchmark using
300,000 identical 15-bit synthetic reads matched checksums and measured
56.8778ms (bit-by-bit) versus 4.6637ms (packed) on this machine.
Do not substitute this parser-only throughput for title/game FPS.

The eight 1GiB VADs persisted in 0305 (per-base 5,749 -> 5,773MiB
committed, 5,027 -> 4,972MiB sampled valid); mimalloc page probes,
14,550 mip COM reference retirements, and virtual-address slack do not
identify last owner/alias/GPU readers/fence or OS decommit. **Proven
recoverable memory remains 0MiB**. Native base p95 target <=16.667ms
remains **IN_PROGRESS**; 0305 p95 33.2ms is not an A/B speedup.

### Integrated verification and one draw-gated quick smoke: 0918

The follow-up finished `cargo test --workspace --locked`, Clippy
`--workspace --all-targets --locked -- -D warnings`, `cargo xtask policy`
(604 files), and `git diff --check`, each exit 0. The dedicated new
tests passed: real pipeline stream parser 1, XMA bit/next-frame 2,
Win32/CRT fread large/error/concurrent 3, Python QPC join 4 and capture
runner 18. An isolated quick executable was built successfully with
SHA-256 `233867f610a333fce3fca67aa4db5b290445d9f63524aefd620eb68748fafd70`.

The one subsequent permitted functional game run, private profile
`native60-larp-pipeline-fread-1207-1207-0918` and identical quick
hash, honored PANEL's saved Series X 1440p DLSS Performance E,
LOD0.3, FG2x, Reflex Boost, ambient1.5 and windowed settings.
`GAME_MAX_S=170` with exclusive PID/path/ticks runner and recent
world-draw gate passed (median 4,539 draws/frame). The 60-second
qualified window contained 2,215 QPC base intervals: p50 27.1ms,
p95 34.8ms, p99 38.7ms, max 44.5ms; 2,178 exceeded 16.667ms.
No crash, device loss or 250ms freeze was recorded. Two startup/steady
perf drops included paging and list translation; two Streamline
out-of-order-frame warnings persist, with no new error kinds. The
daylight QA view had no obvious missing geometry or black character
skin, but is not nighttime or full image-parity proof. GPU busy,
scanout p95/p99 and DirectStorage exclusive serial cost are unmeasured.

Post-window process WS 18.52GiB, private 12.64GiB, commit 23.86GiB,
dedicated VRAM 7.40GiB and shared GPU 3.54GiB overlap and cannot be
added. The higher numerical p95 than 0305 (33.2ms) is **not** an
A/B regression: new scene/startup state, opt-in instrumentation and
memory conditions were not controlled equivalently. Physical reclaim
demonstrated remains 0MiB; title watchdog unchanged. Native base p95
<=16.667ms remains **IN_PROGRESS**.

After 0918, the Python report helper left one untracked
`preset_audit.cpython-314.pyc` in the source tree. It was preserved
outside Git in this capture's private folder. All four capture.sh
Python calls now use `-B -I`, and an additional static runner
regression checks this invariant. Final confirmation after the patch:
19 capture tests passed; Git Bash syntax passed; policy 604 files
passed; `git diff --check` passed. No further game was run, and
the isolated quick executable hash is unchanged.

## Long-session warning audit (2026-12-07)

The player's approximately 108-minute session contained 119,163 warnings and
one error. The warnings include 46,714 Streamline budget warnings and the
same number of layer messages wrongly treating result 39 as a failed DLSS
evaluation. Streamline 2.14.16 checks the budget after recording the work;
the layer now recognizes that result as success without hiding the SDK's
warning. The 11 out-of-order and five mutex-related FG skips are separate.

The first host out-of-memory allocation was a 32 MiB upload. Available
system commit fell from 11.7 GiB early in the run to 1.5 GiB before that
failure and 0.8 GiB near the end, with 0.4 GiB physical memory free. The
subsequent failures included 13,346 uploads, 11,800 shared buffers, 142 UAV
buffers and two readbacks. The terminal error was a lazy landing that could
not fetch the card's authoritative bytes; it is not safe to report those
bytes as landed. A single unaligned host CBV warning also followed allocation
failures. The WARN-only log does not establish which owner retained the
memory, and no physical reclaim or new frame-time result is claimed.

Corrections: a transient sparse-heap OOM backs off instead of disabling
growth permanently; a zero-spare upload pool reuses a fence-retired fitting
block before trimming; an indirect budget allocation may retry on the next
recording. Mip diagnostics distinguish known upload refusal and detile
failure from missing coverage, and an incomplete replacement does not
displace a complete previously published texture. The original warning
conditions remain visible. Actual upstream LARP revision 6410ff7e was
compared with this tree. Ports include cancelled DirectStorage mip reads
(21c1c03e), XAsync completion/wait (87e3ce90), bounded sparse span arithmetic
(555f4531), borrowed whole mip layouts (8c337474), and raw/structured null
buffer UAVs (eab4d218). The small-buffer slab and mip-cap proposals were
not duplicated: this tree has its own buffer pool and opt-in idle mip cap.
No setting that cuts image quality or changes fence order was introduced.
The long-session memory owner and FG skips remain open; a live session of
comparable length with memory attribution is needed to test recovery.

Validation: the integrated workspace test suite, Clippy with
`--workspace --all-targets --locked -- -D warnings`, the asset policy
(608 files) and `git diff --check` all passed. No game run or player
executable replacement was performed for this audit.

### Follow-up: recovery, lifetimes and attribution

The previous audit was pushed to the private main as cd4769a4. In the same
108-minute log, 256 folded performance warnings have system commit samples.
Free commit reached 0.6 GiB, later recovered to 7.3 GiB, and fell again. This
does not establish a monotonic leak or attribute the charge to this process.
The geometry heaps stayed at 1,152 MiB after minute five; the stream pager
peaked at 2,387 MiB and ended at 2,382 MiB. Neither cumulative upload traffic
nor the number of allocations ever made is retained memory.

The demand readback keeps at most one completed 1 MiB buffer. If a larger
allocation fails, the existing buffer and an exact remainder can be used
in one GPU submission; failure before submission cannot publish any bytes.
Initial geometry upload refusal now retires only the matching generation and
returns to the caller's existing original-memory path. A permanent sparse
heap failure concurrent with an OOM cooldown is no longer ignored.
The Reflex frame table preserves pending present associations when abandoned
simulations fill it. Dead weak descriptor span registrations are pruned;
the opt-in allocator census preserves the original allocation record on
failed realloc and does not erase a new allocation at a reused address.

The existing paging warning now carries process commit and working set beside
system commit and limit, with missing samples distinguished from zero.
`VICTORY_FG_PRESENT_TRACE=1` adds last host marker and Present observations
to the existing SDK skip warnings, not per-frame logs or proof of SDK frame
identity. The terminal landing failure now includes requested bytes and range
count. These changes do not establish a GiB-scale reclaim, a frame-time gain,
or a cause for the five SDK mutex skips. No picture settings were changed.

Also ported LARP a727d701: a refused target-page protection must not publish
the detour trampoline or consume its relay slot. The Win32 mapping refusal
and executable RIP-relative trampoline cases exercise the production path.
Validation: GPU unit suite 1,054 passed, 50 ignored; workspace tests with
four test threads passed, Clippy default and all features with warnings
denied passed, asset policy 608 files passed, and 27 Python analyzer tests
passed. No title run, release executable replacement or live memory/FPS
measurement was performed.

### Follow-up: LARP memory policies

The four opt-in adaptations from upstream e15cd818, ed3d31d0, e1594294
and 6308c71d, their exclusions, hardware API checks and validation status
are in [the LARP parity notes](larp-parity-2026-12-05.md#long-session-ramvram-policy-follow-up-2026-12-07).
The launcher defaults and picture settings are unchanged. Logical cache
capacity and WDDM hints are not measurements of physical memory savings.

### Follow-up: idle send storage, mapped pool and owned descriptor references

Three opt-in paths (2026-12-07, no new gameplay):

- `VICTORY_SEND_IDLE_TRIM=1`: the host-pressure sweep takes only returned
  send buffers idle for at least five seconds, under the same spare-pool
  mutex that a new submission takes them from. A take clears the idle age;
  returning after completion starts it again. The sweep does not wait for
  the mutex or inspect in-flight storage. Release is outside the mutex and
  large buffers use the existing asynchronous destruction path. The
  earlier census saw 248 MiB spare and 176 MiB peak in flight (above);
  idle age is unknown, so 0–248 MiB is only a capacity bound for that
  snapshot. Recreating a long-idle large buffer can cost driver time.
  A distinct release log reports capacity removed, not OS RAM reclaimed.
  Prewarm returns no longer subtract from another submission's in-flight
  count; the spare count is also updated when a buffer is taken.
- `VICTORY_POOL_MAPPED_PRESSURE_ZERO=1`: only fully empty PC-mapped copy
  blocks are trimmed to zero under the existing hysteretic host-pressure
  signal, both at demand allocation and sweep. The earlier ownership
  audit bounds these spares at 64 MiB on the pressure sweep and up to
  128 MiB before it. Fitting retired pieces are reused before trimming;
  live/resting pieces, GPU/BAR pools and staging's warm spare are unchanged.
  New heap creation can cost more if pressure persists; no physical gain
  or stutter reduction is established.
- `VICTORY_KEPT_MOVE=1`: transfer the owned COM reference passed to
  `HostHeap::keep` directly into a changed non-null slot, avoiding exactly
  one AddRef and one Release. Borrowed references, identity checks, pins,
  ownership flags and old-resource retirement stay the same. Historical
  descriptor counts do not identify eligible owned publications; the
  actual frame-time saving is unmeasured.

The three switches stay off in code and in the launcher. The historical
CPU and shader audits did not reveal another proven above-noise cut;
no new shader arithmetic, quality setting or barrier change was made.

Validation: all three targeted regressions passed, including actual D3D12
owned-reference replacement in all four storage modes and concurrent
replacement during a pin. GPU diagnostics: 1,177 passed, 57 ignored;
locked workspace: all suites passed (GPU 1,078, shaders 448, HLE 254).
Both strict workspace Clippy modes, asset policy (609 files) and diff
checks passed. Logs: local data directory `issues/pressure-idle-20261207`.
The installed player and both external PGO executable hashes are unchanged.

See [LARP memory activation and native frame validation](larp-memory-activation-2026-12-07.md) for the subsequent review, ports and capture results.

See [audio deadlines and native frame tail](larp-audio-tail-2026-12-07.md)
for the subsequent audio, RAM admission and streaming ports.

See [long-session private commitment audit](memory-audit-2026-12-08.md)
for the 40.1 GiB incident, two instrumented captures, exact retirement and
cache-lifetime experiments, and the unmet 16 GiB PrivateUsage target.

The [recording, descriptor and streaming review](larp-hotpaths-2026-12-07.md),
[additional cache and translation hotpaths](larp-more-hotpaths-2026-12-07.md)
and [water and reflection candidates](larp-water-2026-12-07.md) were integrated
with the memory audit. The complete serial workspace run reported 2,196
passing results (including the isolated child result), zero failures and 71
ignored; strict workspace Clippy, asset policy (634 files), 20 capture-runner
tests and diff checks passed. Experimental water restoration and memory
policies remain opt-in; no new gameplay or frame-time result was obtained.
The existing-profile PGO player built successfully; LLVM discarded stale
control-flow counters. All 16 selected lighting shaders validated as DXIL
in the new executable. The standalone pipeline creation check refused all
16 with an invalid-parameter error, reproduced with the previous installed
executable under the same test environment. This check does not establish
live pipeline or visual parity.

The next activation and open-PR review is recorded in
[the 8 December activation review](larp-activation-2026-12-08.md).

## Cumulative native-frame architecture trial (9–10 December 2026)

See [current cumulative native-frame findings](findings-native-cumulative-2026-12-10.md): seven player defaults now on for cumulative trials, B p99 46.1 ms versus A 58.9 ms, incomplete B2 and no full-fidelity or 60 FPS p99 claim. The detailed implementation record is in [architecture overhaul](architecture-overhaul-2026-12-09.md).

## The three floors in Series X (10/12 evening): the title makes 60, the CPU chain 21.8 ms, the card 23 ms

In [findings-floors-2026-12-10.md](findings-floors-2026-12-10.md).

Evening of 19/12 (recorded frames, the recorder, Reflex, the driver's store): `findings-lab-2026-12-19.md`.
