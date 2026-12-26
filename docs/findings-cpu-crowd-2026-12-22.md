# The crowd: every other thread the layer starts (claude/cpu-crowd, 22/12)

Records and benches only, no game run. Thread times are from the `cpu ms a frame ... by thread name` lines of three
runs of 19/12 (`control-173149`, `BURN_LIST`, `BURN_SUBMIT`), thread ms a frame of 1,159 to 1,305 frames.

## The budget, by name

The 41 to 56 ms called "ours besides" on 10/12 is the A/B group of every `victory-*` thread but list, submit and wide:
45.5 to 47.2 ms here. Streaming and the XMA decoder are outside it (group `rest`).

| thread | thread ms | woken by | what it does | the console |
|---|---|---|---|---|
| victory-land | 13.2 to 13.6 | each landing | shader writes back to title memory | one memory |
| victory-wide (pool) | 10.4 to 10.5 | refresh jobs of the line | compares and copies title bytes (spin already off) | one memory |
| victory-relay | 8.9 to 9.3 | each flight that has run | lands, then sets fences | fences by the card |
| dstorage N (pool) | 7.3 to 8.1 | the title's requests, about 90 to 115 a frame | reads, zlib and BCPack, copies | hardware decompression |
| victory-send | 4.7 to 5.1 | each submission | `ExecuteCommandLists` | doorbell |
| victory-apu | 3.5 to 3.8 | the title's XApu commands | Opus decode | hardware |
| victory-views (pool) | 3.5 to 3.7 | the heap pass (once a frame), picks by index | buffer view looks | none: the card reads the records |
| victory-records (pool) | 2.9 to 3.0 | each fork of a heap round (about 40 a frame in a flight record of a slow scene) | title descriptor records into host descriptors | none |
| XMA decoder | 2.5 to 2.7 | 2 ms park (500 looks a second over 350 contexts) | XMA decode | hardware |
| victory-aside | 2.5 to 2.6 | once a frame | the heap pass | none |
| victory-heap-sync | 2.0 to 2.2 | each submission, and early rounds every 4 ms of quiet | asks which heap pages changed | none |
| victory-late-wait | 1.5 | each flight | settles flights, resets host lists | command memory reuse |
| victory-under | 1.2 to 1.3 | landings under flights' writes | title bytes under writes | none |
| bury, pretake, mip-maker, watchdogs, samplers, telemetry, menu, card-awake | under 1.3 together | timers of 2 to 250 ms, or work | | |
| D3D Background Thread (the driver) | 23.8 to 46.5 | pipelines made | compiles them again, optimized | compiled ahead |

The title asks `AcpHalAllocateShapeContexts` for 350 XMA contexts and nothing else (read in its code). How much of the
XMA thread's time is decoding and how much its wakes is not measured: `idle_wait_ms` in `audio.rs` measured half in the
wake on 29/11 (500 wakes a second; `VICTORY_XMA_IDLE_WAIT=6` was flat in frame time).

## The heap pass: a round that looks only where something can differ (built, on)

`heap_buffer_pass` looked in full at every slot written since the last pass and at a sixteenth of all buffer slots
(65,000 to 93,000; about 6,000 looks a pass). A slot of the sixteenth is now left as it stands when its record is the one
its range was found from and its host slot was made from, the view lives, no table holds it and the range's copy is not
dead. What the look would find again is what the slot shows. Written slots are looked at in full as before; a slot of the
round is looked at in full at every 16th of its rounds, so every 256th pass where it was every 16th.
`VICTORY_HEAP_INCREMENTAL` asked a global mark of the host copies too, which moves too often: not asked here. The
verdict is 8 bytes a slot up to the highest buffer slot (some 10 MB at most), made by default.

Bench: `draw::heap_buffers::pass_bench` (the real pass and heap; 70,000 views of 3,600 registered buffers, 1,500 written
a pass, the player's switches, both arms alternating, medians of 7 rounds of 48 passes; other builds beside). The first
form of the bench did not register the buffers, so the views fell into a few windows and its comparison test passed with
a pass that never looked at a written slot again; both are mended.

| thread ms a pass | full looks | verdicts |
|---|---|---|
| run 1 | 3.68 (3.47 to 3.96) | 2.30 (2.27 to 2.48) |
| run 2 | 3.27 (3.19 to 3.59) | 2.12 (2.07 to 2.27) |
| review, 4 runs | 4.01 to 4.76 | 3.16 to 3.78 |

0.8 to 1.4 thread ms a pass, a fifth to a third; not measured in the game. With nothing written the verdict pass takes
0.37 ms (full looks 1.49), so what is left is nearly all the 1,500 written slots. (The review read 2.1 ms with nothing
written; not reproduced.)

## The records pool: a small round is begun alone (built, on)

A round for a submission finds some 20 changed pages (320 a frame over some 15 rounds): less work than waking the pool.
The records pool now begins a batch on the calling thread and wakes the others only if it is still at it after 100 us
(`VICTORY_RECORDS_ALONE=0`: as before). The pool of the views picked by index keeps its fork: the lists wait for that
pass. Bench: `descriptor::sync_bench` (the real `sync_heaps`; 85 new records a page).

| round | forked, thread ms (wall) | alone first 100 us, thread ms (wall) |
|---|---|---|
| 20 pages of 64 KiB, 3 runs | 0.22 to 0.24 (0.095 to 0.104) | 0.11 to 0.13 (0.109 to 0.122) |
| 20 pages, 1 run (this review) | 0.126 (0.052) | 0.063 (0.062) |
| 80 pages, 3 runs | 0.32 to 0.41 (0.117 to 0.161) | 0.32 to 0.38 (0.203 to 0.231) |

At 15 rounds a frame that is 1 to 1.5 thread ms, for 0.01 ms of wall a round on the heap-sync thread, which the
submissions of the logs of 19/12 did not wait for (0.00 ms). A trade, and not measured in the game: the A/B of 29/11
switched both pools together (p50 -0.16, p95 +1.07, one run), and the views pool is on the chain.

## XMA: a frame read its whole input buffer (built)

The decoder copied the voice's input buffer, into memory zeroed first, for every frame of 512 samples. The parser now
reads the title's buffer where it lies, a few bytes at a time and by value (`xma::Packets`), so a frame costs its own
length. What the copy alone took a frame (one thread, 64 buffers in turn):

| buffer | 8 KB | 32 KB | 128 KB | 512 KB | 1 MB |
|---|---|---|---|---|---|
| us a frame | 0.13 | 0.65 | 2.8 | 10.5 | 167 (the allocator takes fresh pages) |

The title's buffer sizes and the frames decoded a game frame are not known, so neither is the gain in the game.

## The records of the view heap: who writes them (read in the title's code, not switched on)

heap-sync and records are some 5 thread ms. `VICTORY_PORT_DESCRIPTORS` has the title's six stores say the slots, in
place of asking the write watch and comparing pages; off since 05/12 (no frame gain), and one record was found then
that no store had told of, which makes the fallback look at every page from then on.

- The tables' memory comes from two allocators (graphics and compute), and their three callers fill through the two
  hooked fillers. The persistent global tables are filled by `CopyDescriptorsSimple`, so through our calls. No other
  writer was found among the table writers. A copy of records by other code is not ruled out by this.
- The fallback judged a record at once, though it runs beside the recording and a store marks its slot after it
  stored (after the whole copy, for `memcpy`). A look in between made it exhaustive for the run. It now counts a miss
  only when no mark has told of the slot two frames later (built). Whether 05/12's one record was that is not known.
- Needed to switch it on: one diagnostics run with `VICTORY_PORT_DESCRIPTORS=1`,
  `VICTORY_PORT_DESCRIPTORS_EVERY=1` and `VICTORY_PORT_DESCRIPTORS_CHECK=100000` that reads "0 view records missed".
  A wrong record is a wrong picture, and the sampled fallback can leave one standing for many frames, so no run of it
  means no switch.

## victory-wide: what forks it

Flight records of 20/12 (the helpers have no ring, so their work is not attributed): 6 to 11 forks a frame in play,
nearly all the submitting thread's refreshes of copies (3 to 4 ms of its wall time) and the send thread's card copies.
The pool's 10.5 thread ms is the compare and copy of the title's bytes: it falls with what is refreshed, not with the pool.

## The driver's background compile

Probe `victory-gpu/examples/background_compile_probe.rs`, RTX 4070 SUPER, 96 compute pipelines a set.

| asked | seen |
|---|---|
| nothing | 4 threads from the first second, 2.75 s of processor, then nothing for 100 s |
| `DISABLE_BACKGROUND_WORK`, then make | no background work |
| then `ALLOWED` | 16 s of processor in about 5 s: the work was kept, not dropped |
| `DISABLE` while working | threads gone within a second; nothing resumed in 30 s after `ALLOWED` (dropped or already done: unknown) |
| code already made | card time unchanged |
| threads held to 2 logical processors, no mode | about 2 processors' worth instead of 4, same total work |

`DISABLE_*` is refused to a process unless the PC is in developer mode (the API's documentation), so it is no form for a
player, and it only puts the work off. `VICTORY_D3D12_BACKGROUND=0` exists for a developer's PC.

**Not verified:** what the thread takes in the world since the preload waits for the driver and Windows no longer
compresses the store of pipelines (adf576226, 19/12 20:51). Every run with the per-thread line is older: the driver took
4 to 14 ms a frame in the first 24 s of the world of `BURN_LIST` and 34 to 98 later, and 28 to 48 ms in the mean of three
runs, which a wait for quiet at the end of the preload would not see if the recompile starts late. The runs after the fix
have no such line. To settle it: the next A/B run's "by thread name" line.

## Next, by size

| what | thread ms | model | work |
|---|---|---|---|
| the driver's background compile | 4 to 110 | see above | read it in a run after the store fix first |
| dstorage: split a request's time into read, zlib, BCPack and copy (`VICTORY_DSTORAGE_STATS=1` prints it) | 7.3 to 8.1 | about 75 us a request | one run with the stats, then the cut |
| XApu Opus: `opus-pure` has SIMD for x86 in part (no x86 path in its FFT); time a frame against libopus | 3.5 to 3.8 | decode alone | offline bench, then a C dependency |
| records of the view heap by the title's stores | 2 to 4 (inferred) | asking and comparing pages | the run above |
| XMA wakes | under 0.5 | half of the thread at 500 wakes a second | `VICTORY_XMA_IDLE_WAIT` |
| heap pass: the written slots | under 1 | 1,500 looks of about 1 us | make the range where the record is written |
| late-wait: fewer host list resets | under 1.5 | 85 resets a frame | |
