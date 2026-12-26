# The table ring was copied to memory the card does not have (claude/said-writes-ring, 24 December 2026)

Built, on by default, **not compiled, not run**. No game run and no replay. From the logs of the openings of 24/12 (camera
turning, player's settings), one flight record (set1224-1224-1833), and the code. **A small cut: at most 0.1 ms of frame by
the model below, under the noise.**

## The finding [code]

With `VICTORY_NATIVE_R2=2` the heap's one buffer is a reserved buffer. Its first 16 MiB, the gap where the table ring
lies, are mapped to no tile (`native_r2.rs`, `map_in_hole`: the three `queue_tile_map` calls all start past the gap, and
nothing else maps tiles of it). The refresh of that buffer still copied the ring from title memory, sent it up and had the
card copy it into that buffer. There is no memory there: the card drops the write, and a shader that read those offsets
would get the same with or without the copy. So no proof about the title or its programs is needed to leave it out.

The player's run uses that buffer [log, set1224-1224-1833]: its heap copy is 190 MiB from R2's first byte, which is the gap's
16 MiB and the arena's 174 (73 and 51 mapped, 50 ordinary), the case `mixed_card` answers with the reserved buffer.

[findings-heap-guard](findings-heap-guard-2026-12-24.md) left the ring copied because it needed "no program reads it
through the buffer (inferred, not shown)". The mapping settles that.

## How much of the copying it is [data: the "native r2" line, world lines only]

| MB a frame, median of each opening | least to most over 25 openings (set1224-1110 to -1833) |
|---|---:|
| copied out of the ring (the heap's first 16 MiB) | 4.3 to 5.0 |
| copied out of the whole heap | 8.0 to 12.0 |
| the ring's share of the heap's copies | 37 to 48 % |
| all bytes sent up | 12.0 to 15.8 |
| the ring's share of all bytes sent | about 30 % [inf: the line counts copies, not sends, by place] |

The ring is asked about some 8 times a frame as part of the refreshes of the whole buffer (128 to 139 MB asked a frame).
The title writes 2.4 to 3.2 MB of tables a frame there (set1224-1833); the copy takes more, by inference because a block
the ring holds open is told as written at every asking. Two more openings (1650, 1659: loading or standing) are left out.

## What it costs [data: one flight record, 297 frames; the ring's part is a model]

- Refreshes of the heap's copy: 0.58 ms and 4.8 MB a frame on the submit line, 1.00 ms and 7.2 MB on the wide threads.
  With time in proportion to bytes the ring is 38 % of them: about 0.2 ms of the line and 0.4 thread ms beside it.
- "copies in the card's memory: taken" on the send thread: 1.01 ms a frame for all copies. The ring's 30 % of the bytes is
  0.3 ms at most: the ring goes in long runs, so its share of the time is likely less (inferred).
- The bus and the card: 4.6 MB a frame less over the bus (the up queue, on in the game) and copied card to card on the
  drawing queue (about 0.03 ms of card, by the replay's 0.135 ms for 18.5 MB, findings-copies-who).

**Predicted** for the frame: **at most 0.1 ms**, under the 0.3 ms of noise. Only the submit line's part counts: at most
0.2 ms of the line, at 0.48 ms of frame a ms of line (burn1). The send thread's time is not on the critical path walked
before (findings.md, "Recorders and the three placement switches": submit, relay, list, records; no send), so it is not
added [inferred, not walked again today]. No run of its own is worth a place of the three a day. It stays on because it is
less work for the same picture.

## What was built

`Shadow::refreshed_from` (`shadow.rs`, `native_r2::untiled_below`): a refresh of the heap's buffer, and the two looks that
tell it would copy nothing, begin at the first byte that has a tile. `VICTORY_RING_UNSENT=0` turns it off (live with
`VICTORY_AB`). No title patch and no new title fact: the title's two table allocators are already hooked.

Unchanged: any other copy over title memory, the heap records round (it reads the ring from title memory with the
processor), the guards' openings for the ring, and every run without the gap.

## The picture

No change is possible through this buffer (no tile). A fault would show as descriptors or constants wrong everywhere at
once, or a removed device; neither follows from the code.

## What a run must show

No run for this change alone. On the next run of the build that holds it, read in the log:

- "watch path by 16 MiB ... copied": no 0-16 MiB entry (4.3 to 5.0 MB a frame before).
- "bytes of submissions' own sent up per frame": about 4 to 5 MB less than the 12 to 16 before.
- The picture as before.

For a number (not expected to show in the frame): build with `--profile quick -p victory --features ab` and add
`VICTORY_AB=2,VICTORY_RING_UNSENT`; in an A/B line the 0-16 MiB copies are then about half.

## The other doors, and why none is written

- **The ask (1.17 ms in the middle frame, 1.74 in the longest tenth) is not the ring and not the heap.** The submission's one
  asking is 300 to 316 kernel calls a frame that walk 1.41 to 1.49 GB, all outside the heap (the heap is guarded, not
  asked). At the 2 to 4.5 ns a 4 KiB page and 0.4 us a call measured before (`watch/asking.rs`, `tight`) that is 0.8 to
  1.7 ms: the price is the length walked, not the bytes written. A hook at a door does not shorten a walk unless every
  writer of the walked range is known. **Which ranges are walked** is known from the census of 3/12 only (findings,
  "claude/mem-census": the CPU-only 16 GiB reservation 564 MB, R2 to R4 and R0, the page pool 287 MB, the 1.3 GB pool of
  write-combined buffers 168 MB, by the first address of each asking; R2 to R4 are guarded now). Asking less or coarser was
  measured and rejected there (tried.md, "Rejected on paper 3/12 (claude/line-cut)": ASK_LINE, ASK_REGION, ASK_PRUNE,
  WATCH_LAZY). Today's walk is larger (1.45 GB against 0.9 then) and has stood at 1.3 to 1.7 GB in every kept log since
  13/12; its make-up today is **not measured**. A diagnostics build with `VICTORY_MEM_CENSUS=1` gives it.
- **The dynamic buffers' lock and unlock:** the lock has 16 direct callers beside its ring wrapper and two branches that hand
  out the address without the map call (read before, said-reads). Not complete: rejected.
- **The per-frame pools** (most of the other 5 to 7 MB of heap copies): bytes shaders read, written once. A statement would
  not take a byte off them. Rejected.
