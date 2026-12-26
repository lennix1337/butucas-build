# The list threads' tables: what one costs, and the per-draw windows (22 December 2026)

RTX 4070 SUPER, Ryzen 9800X3D. No game run. Counts are read from a recorded street frame (`frame.bin`, rec1219b);
times are the bench on the real `State::tables` (`scripts/lab/listbench.py`) with the player's switches.

## A frame's tables

| what | a frame |
|---|---|
| tables made afresh (the title's ring lies past the host heap) | 10,600 |
| tables copied from a staged slot | 1,000 to 1,300 |
| records of the fresh tables | 82,600 (68,000 buffer views, 5,000 to 8,000 textures, 5,000 unordered) |
| of them raw R32 views into the card's heap (a draw's constants) | 37,300 (45 %), 16,500 the first of their list to name the window |
| distinct views in the frame | 17,600 |
| views the frame before did not name | 9,900 (9,400 buffer views, mostly 17, 32 or 72 dwords of a draw's constants) |
| whole tables the frame before had | 15 % |

## What the console did

The title builds a 32-byte record when it makes a view. Its table fillers copy those records and nothing else
(`D:\VIctory-data\rea\INDEX.md`, "Descriptor table fillers"). It allocates a table only when a root slot changed. A draw
whose constant block changed gets new bytes and a new raw view of them (0x144d9f200), so the console wrote those records
anew too. That view is an address and a size over memory both processors read.

## Built: those windows are made from their record (on, no switch)

`descriptor/host/window.rs`. With `VICTORY_NATIVE_R2` the bytes lie in the card's memory, in one buffer: the host
descriptor is a function of the place and the count of dwords. The record holds both.

| a record of this kind | before | now |
|---|---|---|
| find the view | thread's map, then the views table | decode the record's words |
| first of its list | host copy looked up, view and twin built, entry inserted | driver call, kept per thread by (place, dwords) |
| put in the slot | two copies | two copies |
| bring up to date | host copy looked up again, refresh asked (answered at once, nothing to send) | nothing |

Probe, one thread, best of 7 runs of 1 M calls: `CreateShaderResourceView` of a raw buffer view 71 ns (89 ns into a
shader-visible heap), `CopyDescriptorsSimple` 3 ns.

Exact: the bench made each window both ways and compared the descriptor and twin bytes, the stride word and the address
word: more than 200,000 windows, none differs.

The bench's windows are now in the card's memory, as the game's are (`LISTBENCH_WINDOWS=4`: 23,880 windows a frame in
fresh tables, 44 % the first of their list).

### Measured (bench, other builds running beside it)

| what | before | now |
|---|---|---|
| one window record of a fresh table, timer in the slot loop, 5 alternating runs | 266 to 294 ns | 84 to 94 ns |
| the same, 23,880 a frame | 6.6 thread ms | 2.1 thread ms |
| whole bench, same executable, windows path off and on, 5 pairs (thread ms a frame) | 35.5 to 39.0 | 32.7 to 34.9, median pair -4.1 |
| whole bench, executable before and after, 8 pairs in turn | median 39.1 | median 33.4, median pair -5.2 |

Two more series of whole-bench pairs gave -3.7 (9 pairs, -13 to +2.9) and -0.5 (9 pairs, -1.9 to +0.9): the machine's
other work moves a run by 10 ms. The timer is the steadier number. Without windows (`LISTBENCH_WINDOWS=0`) after
against before was +0.6 (9 pairs): every other placed record now pays the look at its words.

In a game frame, at 190 ns and 37,300 records: 7 thread ms (inferred, not measured in a game).

## Where the rest goes

Shares of the samples of the bench as it was before, windows in PC memory, times the 55 thread ms of the game's profiles.
**They are not what removing a part saves**: with half the view builds gone (views carried, below) the time did not fall.

| part | a frame | us each | thread ms |
|---|---|---|---|
| make a view (driver call, copy lookup, raw twin) | 38,000 | 0.25 | 9.5 |
| table and group bookkeeping | 11,800 tables | 0.77 | 9.0 |
| find a record's view (the thread's map) | 80,000 | 0.10 | 8.2 |
| find the buffer's host copy | 38,000 | 0.16 | 6.2 |
| write the descriptor, keep the resource | 80,000 | 0.065 | 5.2 |
| is this view up to date | 80,000 | 0.06 | 5.0 |
| ask for a refresh, declare a write | 73,000 | 0.04 | 2.7 |
| textures: state, upload check, twin | 6,500 | 0.37 | 2.4 |
| take the table's slots | 10,700 | 0.2 | 2.1 |
| second look at the submission | 80,000 | 0.005 | 0.4 |
| not assigned | | | 4.2 |

In the samples after the change, self time: the driver's calls first, then slot mutexes (6.5 %, most under the direct
path of tables inside the host heap, which the bench has three times as often as the recording), `emit_fresh_group` 6 %,
`readable` 3 %, `emit_direct_tables` 3 %. No single function of the bookkeeping holds 9 ms.

## Rejected: views carried from recording to recording

`VICTORY_VIEWS_PERSIST` (off) was measured before (+0.17 ms of frame, `findings.md` ag1; on the do-not-repeat list), and a
descriptor cache shared by all list threads too (patch `view-memo-cbv-straight-1130`: list CPU -0.5 ms, frame 0.0). Tried
again with one lookup a record, the copy held beside the view and refresh requests good until a title write: 27.0 against
27.1 thread ms a frame (22.1 against 22.5 without per-draw views), inside the spread; 7,800 of 16,000 builds gone at best.
A carried view's check costs about what a build does (inferred: both read memory the thread has not touched). In the game
a copy made anywhere drops every carried view.

With `VICTORY_VIEWS_PERSIST`, `mirror_draw_batch` and `mirror_listed` took a carried view without the check the lists'
path makes. Both check it now (a path that is off for the player).

## Left

- The other 45,000 records (buffer views over host copies, textures, unordered views) need the lookups: their host object
  can change.
- Windows of tables inside the host heap (about one table in ten of the recording) still go the old way.
- The host descriptor made when the title makes the view, read by number by the shaders: not prototyped, saving unknown.
  It needs the translator, the root signatures and the owner of the heap.
