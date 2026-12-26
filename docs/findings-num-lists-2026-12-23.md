# Tables of numbers in graphics programs only, built on the list threads (23 December 2026)

**A judge (23/12):** the only arm that runs the layer's own code and looks after every hazard. Measured again: -1.0 bench thread ms (-0.8 to -1.5, five
processes), not -2.2, for +0.2 ms of card. Not worth building alone.

Bench only, no game run. The question: without a new hook in the title, is the old `VICTORY_NATIVE_DRAW`, narrowed to graphics
programs, worth building? A table past the host heap gets 4-byte numbers in the index buffer (in card memory) in place of 32-byte
descriptor copies. A table inside the host heap stays as today: its numbers are the title's own slot numbers, written once (an
identity region at the start of the index buffer; its root value is what it is today). Compute programs stay as they are.

**Verdict: do not build it alone.** About -2 thread ms in the bench (some -3 at the game's counts, inferred), for +0.19 ms of card.

## Why the old form was flat or worse live

| cause | size | how got |
|---|---|---|
| the card reads a number before each descriptor | +0.81 to +1.13 ms (5/12), +0.78 now; graphics alone +0.19, compute alone +0.54 | replay ([findings](findings.md), [up-load](findings-up-load-2026-12-23.md)) |
| the numbers' memory | none of it: the index buffer was in mapped card memory (PC memory would add 0.3) | read in code, replay |
| views made again by every list | list +5.6 ms (nd2 against nb2) before kept views and constants; those two then -5.1 and -5.2 against that first form, not against off | one live run each |
| whole runs with both (gq1, gq1b against gq0) | mean +1.0 and +1.2, p95 +3.3 and +4.1 | one run each, more than the card's price explains |

## Bench on today's tree

`State::tables`, 6 threads, 8,208 tables a frame, 90 of 100 past the host heap, the player's switches, four raw windows a table
of which no (address, size) comes back (`LISTBENCH_WINDOWS=4 LISTBENCH_WINDOWS_NEW=1`: 29,400 met and 13,000 made a frame, the
game has 37,300 and 16,500). `VICTORY_NATIVE_DRAW=1 LISTBENCH_ARMS=0,1,2,3,4,5`: the arms take a frame each in one process. Thread ms a
frame, median of the 7 processes' medians (50 frames an arm each); the difference is the median of the 7 paired differences.
Other builds ran beside (today's arm: 35.1 to 42.6).

| arm | ms | against today |
|---|---:|---:|
| today | 39.5 | |
| `VICTORY_NATIVE_DRAW` as it is (every table by numbers, views kept) | 40.5 | +1.5 (-0.2 to +3.7) |
| **graphics form**: numbers for tables past the heap, windows kept by (address, size) | 36.9 | **-2.2 (-3.1 to -0.9)** |
| the same, a window the way of any kept view | 44.0 | +4.5 (+2.8 to +6.7) |
| the same, no view brought up to date (not exact) | 29.0 | -9.3 |
| the same, records read and no view looked for (not a picture) | 15.1 | -23.2 |

All tables past the heap (`LISTBENCH_PAST=100`, 3 processes): today 38.1, graphics form 35.1, walk alone 9.2.

What is left of the graphics form's 36.9, by those differences:

| part | ms |
|---|---:|
| the walk: tables' heap, key of the records' words, the records read and noted for the second look, the direct tables as today | 15.1 (9.2 with no direct table) |
| finding the view (window cache or making the window, else the kept table) and writing its number | 13.6 |
| bringing what the views show up to date | 7.3 |

## What design A (the title's filler writes the number) takes from this

Needed in any case, and none of it pays on its own:

1. The translator and the bind choosing index tables by stage (today the setting is for every program).
2. The identity region, so that tables inside the host heap need no number written.
3. A fixed slot for a view's life with its release after the lists that may read it have run (`native_kept.rs` has it for
   shader views; unordered views are still a list's own).
4. Windows: a slot by (address, size) with no lookup of a copy (`window_at`). Without it the form is 7 ms worse.
5. The records noted for the second look as they are read, and the views brought up to date from them: the 7.3 ms and most of
   the walk stay in A unless the title says what a table holds.

Not needed: `NATIVE_CONSTANTS`. With `VICTORY_ROOT_CBV=1` (the player's) the constant buffers are root views already (inferred
from the plan's code: they are not in the tables).

A removes at most the 13.6 ms of finding and the key of the records, by this bench; its own floor is measured by nobody here.

## The prototype

Test code alone: `crates/victory-gpu/src/draw/native/num_bench.rs`, arms in `tables_bench.rs`, `#[cfg(test)]` lines in
`native.rs` and `native_kept.rs`. It is not exact (the window slots go round without waiting for the card, and the bench drops
kept views at once because it sends no list) and draws nothing.

A trap met on the way: the bench sends nothing, so kept views' slots never came back, later frames' tables were refused and
looked three times cheaper. The bench now prints the tables refused (0 in every figure above).
