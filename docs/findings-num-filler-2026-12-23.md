# The title's filler writes the number: the parts measured (23 December 2026)

**A judge (23/12): not to be built as it stands.** The large figure (36 to 11 bench thread ms) compares `State::tables` with a bare loop written in the
bench, which leaves out the heap and root look-up, the grouping, direct tables, constants and the table's own bookkeeping, and gives placed views that are not windows no slot. It is an upper
bound, not a forecast. "One fixed descriptor for a view's life" is not true here: a texture's changes with its host copy, its first level and the first level shown, and a
buffer's copy can be replaced; how often is not counted. The next step is in [the sum](findings-cpu-sum-2026-12-23.md).

No game run. RTX 4070 SUPER, Ryzen 9800X3D, other builds running beside part of the runs. Code: the arms and the second test
in `crates/victory-gpu/src/draw/tables_bench.rs` (test builds only; nothing the player runs changed).

The form asked about: a view has one host descriptor at a fixed slot; a number of 4 bytes a title slot, in a buffer in the
card's memory laid out as the title's ring, is what graphics programs read; the list threads look after hazards only.

## The list threads (`State::tables`, `LISTBENCH_WINDOWS=4 LISTBENCH_PAST=90`)

Thread ms for the bench's 8,208 tables, medians of the runs, arms run in turn (`LISTBENCH_ARM`).

| arm | what is done for a record | ms | runs (spread) |
|---|---|---:|---|
| today | views made, tables made | 36.0 | 20 (25.5 to 38.5; two levels, cause not isolated) |
| `records` | found, noted for the second look, brought up to date | 14.3 | 10 (12.2 to 15.5) |
| `said` | the same, but a record that says it is a window: nothing | 10.8 | 15 (8.7 to 12.1) |
| `windows` | `said`, and each window's view made in a slot of the recording's | 14.8 | 5 (13.0 to 15.5) |
| `named-pc` | `said`, and the number stored in PC memory | 11.1 | 5 (8.7 to 12.7) |
| `named` | `said`, and the number stored in the card's memory | 14.8 | 5 (14.0 to 16.1) |
| `records`, every kind skipped | read and noted only | 2.6 | 3 |
| `bare` | the loop | 1.5 | 5 |

- **The hazards decide, and they are the larger rest:** 14.3 ms of which 2.6 is reading and noting. One kind skipped at a
  time (3 runs each, in a block of their own, not in turn; they do not add up): windows 4.8, buffer views about 5,
  textures about 4.5, unordered about 3.
- **A store into card memory from a list thread costs about 4 ms** (`named` against `said`), 50 ns a record, while the
  same store into PC memory is free. The probe below shows the cause on one thread: a locked instruction drains the
  write-combining buffers (that this is the whole of the list threads' 4 ms is inferred).
- None of the arms has: a slot given to a placed view that is no window, its descriptor made again when its host copy
  changes, or the texture tail (`texture_slot_tabled`, `mirror_after`). The savings are upper bounds.
- `VICTORY_NATIVE_DRAW=1` does not pass through `State::tables`, so this bench says nothing about it.

## The title's threads (`title_side_cost_of_numbers`, one thread, 21 rounds, three starts)

| what | ns |
|---|---:|
| a raw view made into a CPU heap | 70 to 105 |
| the same into the shader-visible heap | 75 to 108 |
| view and raw twin, shader-visible | 144 to 204 |
| a record stored in the card's ring | 1.4 to 1.6 |
| record and number (card) | 1.7 |
| with a locked instruction after each table of 7: record alone (PC ring) | 2.2 to 3.0 |
| the same, number to the card | 21 to 23 |
| the same, number to PC memory | 2.4 to 3.5 |

A stub at the filler costs 0.02 ms a frame of title threads at 62,000 records, about 1.2 ms if the title drains the
buffers once a table (not known). A descriptor made at each of the title's 17,100 view methods would cost 2.5 to 3.5 ms.

## Where the number comes from

- **A view of a resource object:** its entry `i`, already the record's second word, if the fixed slot is the entry's.
  Nothing to do on the title's side. How many entries a run holds against the heap's 1,000,000 is not counted.
- **A raw window** (45 % of the records, a new place every draw): the number can be the window itself: one bit, 7 bits of
  dwords (the frame's are 17, 32 and 72), 24 bits of 16-byte places (R2 and the ring are about 14 M places of 16.7 M). The
  translated program then picks the whole buffer, adds the place and ends the reads at the size. No descriptor, no slot,
  no lifetime. **The card's price of that code is not measured** (it needs the translator); it buys 3.9 ms of the bench
  (`windows` against `said`) over a descriptor made by the list thread.
- **A placed view that is no window** (buffer over a host copy, placed texture): nothing releases it, so it needs a map
  from the record to a slot with eviction, and a remake when its host copy changes. Not designed.

## Exactness

- One number a title slot holds one value. So it must be a function of the record alone. A slot of a recording's own
  (`windows`) is not: a table named by two lists (shared and persistent tables) would get two numbers, and the earlier
  list could run with the later one's slot after it was given back. With window numbers built in the shader, or a map
  kept across lists, it is.
- A record rewritten before the submission: the second look (`thin.rs::verify`) reads it as today. A writer that is not
  the filler's stub leaves a stale number; the list of writers is not shown complete
  ([said-records](findings-next-said-records-2026-12-23.md)). A list thread that reads every record anyway can write the
  numbers itself and needs no such list.
- Out of bounds of a window built in the shader: the descriptor gives 0 there, so the program's code must too, for each
  component of a wide load.

## What differs from `VICTORY_NATIVE_DRAW`

That form finds each record's view in a map, builds a table of numbers a draw in a block of the list's, for graphics and
compute, and was flat or worse live (list -5 ms at best). Here the number is in the record (no map for views of objects),
windows need no descriptor at all, and compute stays. By the bench: today 36.0, this about 10.8 (14.8 with window
descriptors). For graphics only (83 % of the bindings, counted) and the live tables at 1.2 to 1.4 of the bench's
(inferred): about 21 to 28 thread ms, against +0.19 ms of card for the index read and an unmeasured price for the windows.

## Verdict

Build in part, and measure first:

1. The card's price of the window built in graphics programs (translator, `lab/upload/idx.py`, three starts). Gate:
   index read and windows together under 0.4 ms.
2. Graphics-only index tables; the number a function of the record, in one place.
3. List threads write the numbers (gathered in PC memory, one copy a list, then a locked instruction: not measured).
4. **The filler stub is not built:** what it saves is that store, and it brings the question of every writer with it.
