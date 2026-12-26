# claude/vram-next (22/12): what the card holds in a long session, and what of it could go back (no game run, nothing given back yet)

Read from the player's log and flight records of 20/12 (session of 36 minutes, 1440p, 2x frame generation), diagnostic
logs of 14/12 and 19/12, and the code. The starting note is
[findings-session-growth](findings-session-growth-2026-12-22.md). No log of a long session names the card's owners yet.

## Is it our processor threads that the full card slows?

Two records of that session, one early (`severe-drop-3`) and the one at 36 minutes (`freeze-6`). CPU rows: per present,
inside the stretch the present marks cover (7.9 s and 11.3 s; the spans cover 20 s, so a 20 s total is not divided by
those marks). Card rows: the record's own per-second history, last 8 s, weighted by frames.

| ms a frame | early | over budget |
|---|---:|---:|
| frame (frames a second in the last 8 s) | 32.9 (30.4) | 43.7 (22.9) |
| list translation, summed over the 6 threads | 103.6 | 106.7 |
| mean list thread, p50 | 16.8 | 16.9 |
| busiest list thread, p50 | 19.4 | 26.7 |
| relay thread busy, p50 | 11.6 | 21.3 |
| of it, landing the copies in the card's memory, p50 | 9.4 | 20.5 |
| resets of host lists, mean (all on `victory-late-wait`) | 2.0 | 11.4 |
| card: title's lists | 20.9 | 14.5 |
| card: title's compute lists | 7.8 | 15.2 |
| card: our sends | 5.6 | 11.2 |
| card: idle | 0.9 | 11.9 |
| of it, before a send of another path (our sends, fetch) | 0.5 | 9.4 |
| of it, the title had not called | 0.0 | 2.1 |

- **The list threads do the same work.** One of them got more of it: that is how the frame's lists divide, and the two
  records are different scenes. "Over budget makes the list threads slower" is not shown.
- **The late record is not card-bound.** The card idles 11.9 ms a frame there, and the frame is 10.8 ms longer; the two
  records between them (`severe-drop-4`, `freeze-5`) have 0.3 ms idle. The card rows are not a budget: they are means
  over one frame in four, they add to more than the frame, and a send's stretch holds the waits ahead of it. Compute
  lists ran on the direct queue here (`VICTORY_ASYNC_COMPUTE=off`); they are kept apart, not added to the rest.
- **The cause of the late frame is open.** Candidates, none shown: our sends (or the fetch) reaching the queue late;
  the relay, whose landing of the card's copies doubled; title fences set later, hence lists called later. The burn
  slope of 29/11 that put the relay off the chain was taken on a card-bound frame and says nothing about this state.
- Resets: 2.0 to 11.4 ms a present, all on the helper thread (the list threads together under 0.03); 2.1 and 2.5 in the
  other two records. Their median is unchanged (10 to 11 us) and 94 % of their time at 36 minutes is in calls over 1 ms,
  with no span inside them, so what they stand in is not known.
- Nothing in the tree evicts but `native_r2`. `residency::pressured()` is the PC's memory and commit, not the card's.
  What a full card changes by the code: no scratch in card memory over 80 % and the spare chunks of it dropped at
  100 %, no empty pool blocks kept at 100 %, new textures made to wait, the sweep letting idle textures go sooner,
  new windows kept out of card memory over 80 %. The records show none of these as a cost of a list thread.

## What could go back

| Owner | MB | Verdict |
|---|---:|---|
| geometry's 128 MiB heaps, free parts | 50 to 220 (estimate) | open, below |
| render targets of dead passes | 0 | 645 to 656 copies, 1,307 to 1,320 MB, none of unmapped title memory and none idle 30 s (runs of a few minutes) |
| room kept for render targets | 1,750 to 1,783 | not memory: what the texture queue leaves free. Given up, the card stood at 10.8 of 11.08 GB and its frame went 22 to 55 ms (`play-defaults.txt`, vram2-1127-1851) |
| free parts of texture blocks | 137 to 687 | tried ([tried.md](tried.md), "texture block holes") |
| free parts of CPU-mapped blocks | 139; 1,326 to 1,594 | the large ones are in recording runs of 19/12 (`VICTORY_RT_HOST=0`, 4,187 windows against 223 elsewhere), not the player's state as far as seen |
| idle mip textures kept by name | capped at 437 | bounded, evicts |
| DLSS-G surfaces with frame generation not asked for | 0 | the feature is not loaded (`streamline.rs`) |
| textures a title slot still shows; ray structures; scratch on the card (at most 1,024) | not known | no line of that build sized them |

**Geometry's heaps.** The pieces' line says `heaps 1748 MB, 1356 MB taken` at 36 minutes, which reads as 392 MB free.
It is not: the first number is every heap of reserved buffers, ray tracing's 4 MiB ones too, and the second only the
geometry's chunks. Ray tracing's tiles were 180 to 230 MB in the diagnostic logs of 19/12, which leaves some 50 to 220
MB free in geometry's heaps over that session. That some of it stays: from one line to another the chunks taken fell
from 964 to 800 MB and all the heaps from 1,300 to 1,292. A chunk is 4 MiB and a heap 32 of them, so a heap goes back
only when all 32 do. Heaps of 4 MiB (what ray tracing's chunks already have) would leave one spare of 4 MiB, with no
copy and no eviction. **Not built:** the MB are not resolved, and a heap is made under the reserved buffers' lock and
the pieces' (`sparse.rs`, lock order), once a chunk instead of once in 32 (up to 43 chunk maps between two report
lines, about 250 while loading) at a cost not measured. Build it if `of 128 MiB X with Y free` shows Y over 200 MB in
a long session, after timing `CreateHeap` of 4 MiB on a full card.

**Seen on the way, not built:** `mapped_room` refuses a window at 80 % of the budget even when it would be cut from a
free range of a block already there, which costs the card nothing. It gives no card memory back (the window goes to
the PC's memory instead), and in the player's configuration the free ranges seen are 139 MB.

## Built

`E-GPU-MEMORY-OWNERS` says in addition, so that the next long session sizes the rows above that are estimates: what the
pieces of the card, CPU-mapped and copy blocks hold (beside their capacity), the heaps of reserved buffers by heap size
with their free bytes, and the texture queue's line with what it keeps for buffer copies and render targets. Log only:
no allocation, lifetime or picture changes, and nothing won yet.
