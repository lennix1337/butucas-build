# Tables read by number: the hazards without walking the records (23 December 2026)

**A judge (23/12):** the figures reproduce (14.8 to 6.0 bench thread ms, equal things told), on a bare walk and only together with tables read by number: by itself it
saves nothing. The check does not compare the order of barriers.

No game run. RTX 4070 SUPER, Ryzen 9800X3D. The question: if every view has its host descriptor already and the shaders
pick it by number, what must a list thread still do, and can it know that without reading the records?

## What a frame's records need

Counted in the recorded street frame (r1219b, the two title frames; the recorder's host descriptors, so a class is what
the layer made of the record):

| records of fresh tables, a title frame | frame 0 | frame 1 | what they need of a list thread |
|---|---:|---:|---|
| all | 77,781 | 82,628 | |
| windows of the card's heap | 37,506 | 38,152 | nothing |
| views of the sparse buffers | 18,428 | 18,212 | the buffer held (its one slot holds it) |
| views of title memory read in place | 5,472 | 5,432 | nothing for a read |
| null | 822 | 3,350 | nothing |
| **nothing at all** | **80 %** | **79 %** | |
| constant buffers left in tables (the others are root views) | 249 | 294 | filled, as today |
| views of host copies of title memory | 6,435 | 6,913 | the range asked for, once a list (1 of 300 had CPU bytes to take) |
| textures only the title writes | 2,639 | 2,729 | upload and state, once a list |
| render, depth and unordered textures read | 2,253 | 2,540 | state, at each change of the list |
| unordered buffers, unordered textures | 3,977 | 5,006 | write declared, state |
| **needy records** | **15,553** | **17,482** | |
| of them different (view, list) | 5,235 | 6,034 | |
| tables with no needy record (constants not counted) | 54 % | 50 % | |

Graphics tables hold 91 % of the records (frame 1: 9,923 tables, 75,055 records, 13,243 needy, 3,997 (view, list));
compute tables (678, 7,573 records) would stay on today's path.

## The form

- When the title's filler writes a table (the hook that writes the numbers), it also writes the table's **note**: the
  numbers of the views in it that can need anything. A view's class is fixed when the view is made and can ride in the
  record's spare bytes, which the title copies with the record.
- The list thread reads the note, not the records. A view of a buffer is brought up to date the first time a list
  names it; a texture or unordered view the first time since the list last changed something (its epoch).
- A table with no note (not in the ring, the note's lap gone, a persistent table) is walked as today.

## Measured: the list bench (`draw/tables_bench.rs`, `LISTBENCH_ARM`)

`LISTBENCH_WINDOWS=4 LISTBENCH_PAST=90`, the player's switches (`scripts/lab/listbench.py`), 6 threads, 8,208 tables and
98,428 records a frame. Thread ms a frame, median (lowest to highest) of 3 alternating runs, other builds running
beside. No arm but `today` makes a descriptor.

| arm | thread ms | what it does |
|---|---:|---|
| `today` | 33.7 (31.1 to 37.2) | `State::tables` |
| `bare` | 1.35 (1.17 to 1.57) | the tables' addresses |
| `walk` | 1.85 (1.81 to 2.10) | and each record's words read |
| `find` | 4.83 (3.92 to 4.85) | and its view looked up |
| `records` | 15.5 (14.0 to 15.6) | and its resource brought up to date (the exact walk) |
| `noted` | 6.7 (6.1 to 6.7) | the note: 65,596 entries, 25,341 bring-ups |
| `noted`, `LISTBENCH_STATIC=77` | 5.1 (4.4 to 5.3) | 77 % of the title-memory buffer views noted as needing nothing (the game's share of sparse and in-place among them): 34,191 entries, 18,690 bring-ups |

The exact walk taken apart (`LISTBENCH_SKIP`, each kind alone over a 4.84 ms walk with nothing brought up to date; the
parts do not add up to the whole, 3.7 ms is in none): windows 89 ns a record (15.5 against 12.6 without them), buffer
views 36 ns, textures 99 ns, unordered views about 120 ns (spread of that one as large as the figure).

**Same things told.** `LISTBENCH_ARM=check` translates each list by `records` and then by `noted` and compares the
ranges to refresh, the ranges shaders write, the textures asked about and each texture's first and current state:
equal for every list, 348,960 items over 12 frames, at 1 and at 6 threads. With `LISTBENCH_STATIC=77`, where the bench's
buffers are wrongly called static, it fails at the first list (54 ranges against 20), so it sees an omission. It does
not compare the order of the barriers.

**What it is worth** (inferred). Against the exact walk the note takes 9 to 10 ms of bench time at the bench's counts.
The game has fewer needy records (17,188 against 34,191 here) and tables a third more: about 10 (7 to 14) thread ms
live, on top of what the form that walks the records keeps. The title's threads get the note to write, about 0.3 ms.
**By itself, without numbers in the tables, it pays nothing**: every record's descriptor still has to be copied, and
that path already answers "up to date" from what it keeps of the view.

`VICTORY_NATIVE_DRAW` differs in this: it reads and looks up all 82,000 records on the list threads and writes a table
of indices a draw. Here neither is done.

## Each hazard, and what rules out missing it

| case | how it is known | ruled out by, or open |
|---|---|---|
| host copy brought up to date | note entry; asked once a list | the same ranges as the walk (`check`); the submission refreshes them as today |
| windows, sparse buffers, in-place reads | class says nothing | `window.rs`; `shadow.refresh` only holds a sparse buffer; `update_watched` returns 0 in place. A UAV of any of them is noted |
| texture upload or decode | note entry; `upload_from` once a list | as today; an upload put off for its budget must not be stamped (not in the prototype) |
| state, barriers | stamp is the list's epoch | every transition moves the epoch; the tested depth target must be in the stamp (not in the prototype) |
| UAV's declared write | note entry | stamp must hold the epoch, `writes_recorded` and whether the draw stores (prototype: epoch only) |
| raw twin, stride word | written when the view's slot is made | a function of the view alone |
| resource kept until the list has run | the view's slot holds it | the slot is given away only after the ring has lapped and the submissions then begun have run |
| record rewritten between recording and submission | not looked at again | the title's ring tables are write-once (its flush code); persistent and block tables must be walked |
| record written by something other than the filler | **not known** | the writer sweep is not complete ([said records](findings-next-said-records-2026-12-23.md)): such a table has a stale or missing note, as it has a stale number |
| view replaced (host copy made again, texture streamed, copy evicted) | first use a list compares what the slot was made from | **open**: the slot may not be rewritten under a list in flight, and numbers already written name it. Needs either a number the layer rewrites in every table that has it, or a second load on the card. How often it happens a frame is not measured |

## Verdict

Build the note only together with the numbers, in graphics tables; not alone. First count how often a view a table names
is replaced (the `again` counter of `draw/native_kept.rs`, in a run with `VICTORY_NATIVE_DRAW=1`, or a counter of the
same compare in today's path): the last row of the table decides whether the numbers can be exact at all.

Not prototyped: host copies and title textures looked after by copy in place of by view (tables with nothing would go
from 50 % to 72 %), the filler's side, anything on the card.
