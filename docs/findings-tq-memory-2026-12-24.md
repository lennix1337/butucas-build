# Streaming, memory and stutters from the fork recompdev/tequila (claude/tq-memory, 24/12, no game run)

Source read: github.com/recompdev/tequila at `520ac57d5` (v0.6.0, GPL-3.0). Its figures are of other PCs: leads, not
results. Nothing below is measured in the game.

## What our own log says stands a frame

[log, flight record] set1224-1224-1110 (24/12, the player's settings), first 35 s of play:

| What stood | Where | How much |
|---|---|---|
| A list's reset letting go of what the list held | the thread that lands flights | 12 of 8 to 45 ms in the first 20 s |
| Of the 14 stacks sampled in them | a ray tracing scratch 9, an input buffer 3, the instance index's upload 2 | |
| Makings of a scratch (whole log) | list threads | up to 42 ms |
| A budget buffer of 256 bytes | list threads | 33 and 9 ms |
| The instance index's upload, 84 KB | a list thread | 36 ms, at the same moment as two others: one stall of the driver |

The first line was not in the reader's list and is the largest. Its cause [code]: the pools of the builds' buffers kept a
number set by hand (4 scratches; 16 inputs, 32 MiB), below what the frames in flight hold. So what did not fit was
released at a landing and made again later.

**It is a fix for the stutters of the first seconds of play; no p95 gain is expected** [log, flight record]. All 12 long
resets are in the first 20 s; none of the 315 resets of 20 to 35 s reaches 8 ms (longest 7.1). In steady seconds the run
made 10 to 30 ray tracing buffers a second (every caller) and its input pool let 1 to 3 go a second, at about 37 fps: a
few a second, not each frame. The 2 stacks of the instance index's upload are mended by its pooling, so only with
`VICTORY_UPLOAD_POOL=1` (the player's default).

**Card memory** [log, code]. From 80 % of its budget (the sweep's measure for the other card pools) each pool keeps at
most its old numbers; with the PC's memory short it keeps none. The card stood at 8.4 GB of 11.0 (77 %) in that run, so
a heavier scene passes 80 % and then has the old pools and their stutter. Releasing all at 80 % was rejected: every call
would make its buffers anew.

## What came in

| Change | From | Switch |
|---|---|---|
| The builds' buffers are kept while asked for within 10 s (128 MiB a pool); what goes is released by `victory-bury` | ours; the idea of keeping what recent use needed is recompdev's (`d8ec9d4`) | `VICTORY_RT_SPARES_KEEP=0` |
| No heap is made or released under the reserved buffers' lock; one heap of a kind is made at a time; a heap that empties is released by `victory-bury`; `CreateHeap` and `CreateCommandList` named in the slow-call log | recompdev `34711ee` (the lock), `2fa71e6` (the idea) | none |
| The indirect budget buffers come from a stock of 16 that `victory-lists-ahead` fills | recompdev `5118fb6`, `2373360` (the idea) | `VICTORY_BUDGET_STOCK=0` |
| The instance index's upload is one of the lists' pool (1,590 makings in that run) | ours | `VICTORY_UPLOAD_POOL=0` (the pool's own) |
| The card kept awake behind menus and black screens (under 500 draws a frame, 180 s at most) | recompdev `accf510` (the finding); the count is ours | **off**: `VICTORY_AWAKE_MENU=1` with `VICTORY_AWAKE_REST=1` |

What the next run should show: no `reset: what the list held, let go` above a few ms; with the card under 80 % of its
budget, `rt.spares_over` and `rt.spares_new` near 0 in steady play; no slow call `asked at list_scratch.rs` on a
`victory-list-*` thread (one on `victory-lists-ahead` is the stock being filled, off the frame's path).

## The card behind a menu: not decided

It costs power (a count all the time the menu shows) and whether the count alone holds the memory's clock on the
RTX 4070 SUPER is not known. To decide: `VICTORY_AWAKE_MENU=1` with `VICTORY_AWAKE_REST=1`, `nvidia-smi --query-gpu=clocks.mem,clocks.gr,power.draw`
in a menu, and the first six frames after leaving it. The fork's other half, the driver's boost, needs our native
Reflex, which is off for the player: not ported.

## Checked

Clippy with `-D warnings` on `victory-gpu`, with and without diagnostics; 111 of its tests for the files touched (2
ignored), in the card's line; `cargo xtask policy`. No replay (none of the changes is in a recorded frame) and no game run.

## In already

- Failed reads tried again: ours retries a file error 8 times and a destination write 12 times.
- Textures and object copies out of blocks and slabs (`pool`, `pieces`), heaps and blocks made outside the pool's lock and
  ahead, scratch chunks kept, retirement off the recording threads, a failed upload's buffer given back.
- Idle pipelines let go only under memory pressure; sparse and mip heap trims.
- The title's code patched for static TLS: ours matches bytes and decodes nothing, so their decoding on several threads
  has nothing to speed up.

## Left out, and why

- **Upload and shared buffers not zeroed** (`19edd85`): some takers count on a new buffer's zeros, so every one must be
  audited first. The slow makings in our log had 0.1 to 0.7 ms on a processor: they waited, they did not zero there.
- **Streaming reads in the title's order** (`9375e00`, from VODKA): rests on a fact of the title's that was not checked
  here (the order in which it gives its ring's slots back). It changes which texture comes first, not the frame time.
  Their tie between classes was not taken either: with 16 workers both reads start at once.
- **Slab of whole ray tracing structures made ahead** (`rt/blocks.rs`, one 30 ms making in 35 s), **the mips' 32 MB upload
  arenas** and **staging blocks** (on the storage threads, not a frame's): not built.
- **Start-up and loading** (device made while the title loads, RT passes and upscaler features ahead, linked mesh stages
  on disk, shorter sleeps on a save's load): not checked one by one, not built. Seconds of start, nothing for p95 in play.
- **Command memory taken before the start** (`eed2bc6`): the slow-call log now names `CreateCommandList`; decide from it.
- Readers' priorities, elastic pager budget, driver cache trim, letting pipelines go, trims for 8 to 12 GB cards,
  relocation in D3D12MA, pager memory kept committed, decoded results on disk, bounded shape cache, depth memory ahead:
  measured here without effect, or for a case the player's settings do not have, or a trade against the 16 GB goal.
