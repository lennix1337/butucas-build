# What a list thread pays for its tables, and two cuts (22 December 2026)

RTX 4070 SUPER, Ryzen 9800X3D. No game run. Everything here is a bench on the real `State::tables` unless it says
otherwise; no shader runs in it and nothing is sent.

## The bench

**Since claude/said-lists** the bench promotes constants to root views as the player's `VICTORY_ROOT_CBV=1` does, which
it did not when the figures below were taken: with it the tables hold no constants and fill none
([findings-said-lists](findings-said-lists-2026-12-22.md)). The two cuts were not measured again that way.

`crates/victory-gpu/src/draw/tables_bench.rs`, run by `scripts/lab/listbench.py <test exe>` (the exe of
`cargo test --locked --profile quick -p victory-gpu --lib --no-run`). A frame of 228 lists of 36 tables each (8,208
tables, 95 % made afresh) with the mix the street census gave: constant buffers in the card's mapped memory, buffer
views, textures, unordered views; six list threads, the submission's second look at the records and the list's close
included. The time told is the threads' own cycles. It does not hold draws and their bind, pipelines or barriers.

Two things of the game it holds since the review of 22/12: each list has a new `State` (the submission takes the list's
and drops it), and a list names 18 distinct constants over and over, so that about 70 % of the asks are answered by
`VICTORY_CARD_FILL_ONCE` (the log of 4/12, tried.md: 8,573 of 12,190 a frame). The switches are the player's but for
four: `VICTORY_NATIVE_R2=1` with no wide layout (the player: 2, wide; at level 2 the bench stops at its start, since the
card's heap waits for the chunk count the loader's hooks raise), `VICTORY_THIN=0` and `VICTORY_TEXTURE_FILL=0`.

About 5.8 us a table before the cuts, 48 ms of thread time a frame. The live profiles had `State::tables` at 50 to 61 ms
of the list threads' 93 to 94 ms (design-list-translation.md; findings.md, 4/12).

Stacks of the six threads before the cuts, sampled on the bench as first written (every constant its own, the `State`
kept from list to list), so the card fills weigh more here than in the game (share of the samples):

| | % |
|---|---|
| `make_listed_with_view` (of it `ListViews::build`, driver view creation: 11) | 20 |
| `card_fill_at_based` (of it the driver under `CopyBufferRegion`: 9) | 19 |
| `readable` (copy lookup 6, textures 4) | 19 |
| `mirror_after` (two slot locks a texture) | 5 |
| dropping the references a fill returned (`AddRef`/`Release` on the chunk) | 4 |
| `is_whole` comparing two interfaces (`QueryInterface` on both when they differ) | 4 |

## The two cuts, both on by default, no switch

1. **No COM calls and no shared counts for a card fill or a refresh.** The chunk a fill lands in is lent to the caller
   (`InterfaceRef`), not cloned (there was an `AddRef`/`Release` pair for each repeat of an ask, about three for a fill
   made); `native_r2::is_whole` compares pointers (`==` on two different interfaces asks each for its `IUnknown`, at every
   refresh of every buffer that is not the heap, on the list threads and on `victory-submit`); the fill counts are added
   once a list (they were atomic adds at each ask on lines all six threads write).
2. **A constant in the card's heap is filled from its address** (`native_r2::source`): every buffer or window of the
   title's over that memory is the heap's one buffer at that place, so for a fill made the lookup of a copy (a
   `Weak::upgrade` on a count every list thread writes, then its release) and the second lock of the card fills are gone.
   The bench checks the two name the same buffer and offset, at level 1; at level 2 with the wide layout that rests on
   reading `place_for`.

Beside them, a table's "up to date for" list holds its first reader in place (it was one `Vec` allocation and free a
table); not measured apart.

**Taken out: a recording keeping its tables' memory.** `State::reset` moved the emptied maps into the new state. On the
player's path there is nothing to move: each submission takes the list's `State` (`detach`) and `recycle` drops it. The
bench had kept one `State` a thread, and even there a new one a list cost no more (41.9 against 42.7 ms, one run each),
so no pool to hand the memory back was built.

The card is given the same commands: the same copies from the same buffer and offset, the same views. No picture test was
needed for that and none could be made: the frame recorder runs with `VICTORY_NATIVE_R2` off, so the replay has no card
fill.

## Before and after

Median thread ms a frame, six threads, four runs of each exe in turn (the reviewer's, 22/12; "base" is the tree without
the cuts with the same bench source).

| bench | base | with the cuts |
|---|---|---|
| the game's fills and `State` | 46.97, 47.45, 48.52, 47.45 | 43.81, 42.37, 43.02, 42.78 |
| as first written | 49.59, 47.73, 48.73, 48.77 | 43.55, 43.57, 42.84, 42.91 |

**-9.7 % of the tables' thread time** with the game's mix (5.8 to 5.2 us a table); the bench as first written said -11 %
(the author's own runs -13 %). Those runs were of the branch with the third cut still in it; with a new `State` a list it
had nothing to move. They were not run again after it was taken out (no card for it), nor at level 2.

**What it is worth in the frame (inferred, not run):** 9.7 % of 50 to 61 ms is about 5 to 6 ms of thread time a frame. A
millisecond of list time was measured at 0.013 to 0.03 ms of p50 and 0.05 to 0.09 ms of p95 (burn30c, lt1, lab 19/12):
**0.07 to 0.2 ms of p50, 0.25 to 0.55 ms of p95**, if the bench's share holds in the game and the slope holds downwards.
The p50 figure is under what a run can tell. The card stays the wall.

## Looked at and not built

- **The fills' copies as one dispatch a list** in place of one `CopyBufferRegion` a fill. The game makes 3,617 fills a
  frame (tried.md, 4/12; the other 8,573 asks are answered without one), and `VICTORY_CARD_FILL_MERGE` joins some of
  those into one copy. The driver's part under `card_fill_from` was 9 % of the samples, about 4 ms, with every one of the
  bench's 13,000 asks a copy: at the game's count that is 1.2 ms of thread time at most, before what the dispatch costs,
  so under 0.04 ms of p50 and 0.11 of p95. Rejected, as the joining of fills was on 4/12. What the copies cost the card
  is not measured.
- **`mirror_after` without the slot locks** (`texture_slot_made_from`: the made lock and the kept lock for every texture of
  every fresh table): 4 to 5 % of the samples; wants a lock-free "this slot holds a resource" beside `made.quick`.
- **The copy lookup of buffer views** (`readable` to `loose_remembered`): 3.6 % in `Weak::upgrade`'s compare loop on the
  windows all threads ask about. A strong reference kept by each thread would hold copies alive past their release.
- `ListViews::build` (14 %) is the driver's view creation; views kept across recordings were measured flat
  (`VICTORY_VIEWS_PERSIST`, tried.md).
