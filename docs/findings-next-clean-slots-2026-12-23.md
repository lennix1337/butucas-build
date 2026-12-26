# Only what the title said is dirty (claude/next-clean-slots, no game run)

The question: at each draw and dispatch our recording derives the bindings again. Can it cost what changed, and not
all? Two cuts were prototyped here, both read flat, neither is in the tree. A dirty mask of our own was not tried. The
split by stage made afterwards ([findings-up-draw](findings-up-draw-2026-12-23.md)) puts it under 2 ms at the bench's hot
prices; the game's price is not measured. No draw of the recorded frame has nothing new.

## The title's side (fast-decomp)

Its flush before a draw works from a dirty mask: new bits are merged into a graphics and a compute pending mask and
cleared at the flush. A bit says "send this again": one of four root tables, or a whole group (all root constant
buffer views, all the other root views, all root constants, all vertex buffers, and the index buffer, the targets and
the like). A table is filled anew only when its contents were dirtied; otherwise the same address is sent again. A
new pipeline or root signature sends the groups again, and graphics and compute share the state, so a change of side
re-sends too.

So the title knows nothing finer than "sent or not sent", and our words are exactly that. A slot with no word since
the last draw is unchanged; a slot with a word may still hold the same value, because a group goes whole. In the game
28,002 of 72,581 root argument calls a frame (39 %, logs of 19/12) are left out because the value is the one set.
At some 6,500 draws and dispatches that is about 11 values a draw, 7 of them new (inferred): a draw with nothing
changed is rare.

## What is done again for what did not change (read in code)

| Work at a draw or dispatch | Again for an unchanged slot? |
|---|---|
| heaps, root signature, pipeline | compared only, no call |
| root argument calls | left out when the value is the one set |
| user data words | written anew; the memo of them (`VICTORY_ROOT_WORD_PAYLOADS`) almost never hit and is off |
| vertex and index buffers, render targets | kept by key (input and target ready caches) |
| constants through a table (`table_cbvs`) | record read, noted for the second look, hashed, looked up in the thread's map |
| the title's own root views | buffer looked up and its refresh asked again |
| root UAVs | refresh and write declared again (a declaration: not shown safe to leave out) |
| memory readiness, stages that read by address | every root collected and asked again; the list's memo answers |
| argument clamp, argument buffer lookup, refresh of the record | per record, not per slot: at every indirect execution |
| descriptor tables (`State::tables`) | not this front's (claude/cpu-tables) |

## Measured (the list bench, 6 threads, the player's switches, a PC shared with builds)

The test executable allocates on the system heap. The still case and the second cut were also run with mimalloc put in
for the run (not committed: the new dev-dependency edge changes `Cargo.lock`, and with it every translation).

- **What a title with nothing new would cost.** `LISTBENCH_STILL=1` (added here): after the first work of a list no
  pipeline, table, constants, barrier or copy. With mimalloc, all ops 13.8, 11.7, 12.9 ms a frame against 28.0, 27.4,
  21.7 in the alternating run beside each; an indirect execution 1.48 to 1.73 us against 2.6 to 3.25 (system heap:
  13.8, 15.4, 16.0 against 32.0, 23.0, 28.4). So about half of what a draw costs is paid with nothing changed at all,
  and the other half is work for what did change (new tables resolved, constants filled, pipelines, barriers). In the still case `bind_inner` is a third of the running samples and the argument
  clamp's batch 17 %.
- **Constants through a table left alone while the parameter came from the same record** (same list, copies and
  textures): 7,298 of 26,676 a frame were left alone, at 8 ns each; the whole loop read 3.93, 3.74, 4.29 ms without
  and 3.86, 3.76, 4.97 with. 10 alternating pairs of the whole list path: mean -0.2 ms, median +0.3, spread 3. The
  old path's hit is a thread-local map look-up and cost almost nothing; the 3.9 ms are the misses, which are changes.
- **The clamp's scratch lent without a reference of the card's** (`ID3D12Resource::clone` in `State::batched`, 4.9 %
  of the samples in the still case): an `Arc` in its place. The samples moved to the `Arc`'s clone (5.8 %); 12 pairs
  read mean -0.3 ms, median -0.2, 7 of 12 lower, spread 4; with mimalloc 12 more: mean +0.4, 5 of 12 lower. Inferred: it is not the call that costs but the locked
  instruction, which waits for the writes to upload memory before it (the clamp's job table), and the next one pays.

## What follows

The two cuts read flat. A dirty mask is untested; [the split](findings-up-draw-2026-12-23.md) gives the game's counts and
what each stage costs. What it found wrong here: memory readiness is not paid at every draw in the game (17 stages a
frame read title memory by address), only in this bench.
