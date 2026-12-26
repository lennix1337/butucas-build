# Graphics tables read by number, inside the real function (23 December 2026)

**Read again and put aside (23/12).** A second reader repeats the saving (10.5 bench thread ms, 8.9 to 11.1) for placed views that stand from frame to frame, some 9.5 for the graphics share. The
prototype's own way for a new view costs 1.6 us, not 0.5 (a global lock): with every placed view new, about 5 are left. It is no runnable form: slots of resource objects can be given
to another view under a list, the numbers' memory has no lifetime, the tables measured are bound as compute with no depth tested, barrier order is not compared.
**Against the card's price it does not pay today:** by the slopes of 19/12, 5 to 9.5 thread ms of the lists are -0.4 to -0.9 ms at p95 and +0.31 ms of card is +0.56 at p95 and +0.3 at p50. Asked again when the card no
longer holds the frame, or with a cheaper read. The set has the counter only: the stats line "views lists made" says how many placed views are new and how many are made from another source.

No game run. RTX 4070 SUPER, Ryzen 9800X3D, other builds running beside part of the runs. **In the bench, the exact form saves 10.8 thread ms
of `State::tables`** (10.0 to 13.6, 22 paired processes). That is over the stop rule of 6. Not built into the layer.

## The arm

`draw/tables/numbers.rs` (test builds), `LISTBENCH_ARMS`. The function is today's with one change: a table past the host heap is `n` numbers of
4 bytes in place of `n` descriptor copies. Kept: heap and root look-up, grouping, the key of the records and each record noted for `thin.rs::verify`,
the list's memory of its tables, direct tables, constants (such a table goes today's way), every view brought up to date, and the check of what its
descriptor was made from. A view's number is a slot of the host heap, found by entry (resource objects) or by the record's words in a map read
without a lock (placed views). A raw window of the card's memory gets a slot of the recording's, given back with the list's other slots. The numbers
are gathered in PC memory and copied to the card once a list.

**Same things told** (`LISTBENCH_ARMS=check`): ranges to refresh, ranges written, textures asked about and their states are equal for every list,
348,960 items, 6 threads, for the exact arms. The arm that brings nothing up to date fails at the first list. The order of barriers is not compared.
No program reads the numbers: the picture is not shown.

## Measured

`LISTBENCH_WINDOWS=4 LISTBENCH_WINDOWS_NEW=1 LISTBENCH_PAST=90`, the player's switches, 6 threads, 8,208 tables, arms a frame each in turn.
Thread ms a frame; the arm's column is the median of 7 processes, the differences are medians of paired differences.

| arm | ms |
|---|---:|
| today | 27.6 (26.9 to 36.2) |
| numbers, windows in slots of the recording's | 17.0 |
| the same, no stamp: every sight of a view brought up to date | 17.4 |
| numbers, a window's place in the number for the program to build the view | 14.1 |
| the same, nothing brought up to date (not exact) | 9.6 |
| the walk alone: records read and noted, direct tables, the table's key (not a picture) | 8.2 |

| taken apart | ms | processes |
|---|---:|---:|
| descriptors become numbers | **-10.8** (10.0 to 13.6) | 22 |
| windows: no slot and no descriptor | -3.2 more (2.3 to 4.0); the program's price on the card is **not measured** | 22 |
| the stamp (the note, one a view and list) | -0.2 (-0.3 to 0.7): nothing to speak of | 7 |
| left: bringing views up to date | 4.4 | 7 |
| left: finding views and writing numbers | 1.6 | 7 |
| left: the walk | 8.2 | 7 |

- The stamp answered 1 sight in 5: it falls with the list's epoch, which this mix moves at nearly every table that writes. Today's path already skips a
  shader view at the same epoch. The note of [num-hazard](findings-num-hazard-2026-12-23.md) saved by not reading the records; they must be read and noted.
- [num-lists](findings-num-lists-2026-12-23.md) read -2.2 for the same idea on the old `VICTORY_NATIVE_DRAW` path: that path's own cost, not the idea's.
  [num-filler](findings-num-filler-2026-12-23.md)'s bare loop (14.3 for the exact walk) was close: 14.1 here.
- **A new view costs about 0.5 us** (every placed view made again each frame, 3,240 a frame: +1.6 ms, 1.2 to 1.9, no lock; with one lock over all
  threads +5.4). The bench's placed records stand; the title makes 11,700 a frame. How many are new words is not known: at most 6 thread ms against the
  saving, if all were. Taking and retiring the slots is not in the figure.

**For the game** (inferred): graphics tables hold 91 % of the records, so about 10 bench thread ms, less the new views (0 to 6). Live list work has run
1.2 to 1.4 of the bench's. The card pays +0.2 ms for the number in graphics programs ([up-load](findings-up-load-2026-12-23.md)); the form with windows
in slots asks nothing more of it.

## Today's arm at two levels

Six threads on three cores (affinity 0x3F) read 34.0 to 34.3; on six cores (0x555) 25.4 to 26.0; free 25.5 to 25.9 (3 processes each). The time told
is thread cycles, and two threads on one core's siblings each take more of them for the same work. It is where the scheduler puts them, under load
above all. The game pays it too; it is not a fault of the code.

## A view whose descriptor is replaced

**A write at a point of the queue does not close it** (`Host::behind_the_card`, the bakes' way). The point splits lists by the order they are sent. A
list recorded before the change and sent after the point would read the new view, with barriers made for the old resource; and a list recorded after
the change may be sent before that one. One slot cannot serve both orders. Its price would be one stop of the queue a submission (7 to 9 us median
asked to run on an idle queue, 9.7 ms once: the bakes' measure).

**Design: a new version takes a new slot.** The list threads write the numbers, so a number need not be a function of the record alone.

- The map holds the record's current slot and what it was made from. A list compares at the view's first sight at a stamp (in the arm's cost).
- Other source: a new slot, the descriptor made there, the map's pointer swapped. Lists recorded before keep the old number, as today they keep
  their copy of the old descriptor.
- The old slot, which holds its resource, goes back when every recording that could have read the map has ended and what was submitted by then has
  run. `draw/native_kept.rs` does this (`VICTORY_NATIVE_STAGE_EPOCH`); its bound and the list's own slot when full come with it.
- Resource objects too go by version, not by their entry. Title heap slots (direct tables, numbers equal to the slot) stay as today.
- No stop of the card, no rewrite of a slot in the air.

## The count, on in every build

The stats line "views lists made" (`descriptor/host/source_count.rs`, one record in 16): views made a frame, placed ones that are no window, and those
made from another source than the same record's last (buffers; a texture's copy, first level, levels shown). In the bench: 19,700 made, 3,030 placed,
none changed (nothing changes there, so the changed counts are untried). Its own cost
is a hash a view made and one look-up in 16; too small for the bench to show (inferred, under 0.2 thread ms). The live runs of 30/11 with `NATIVE_KEPT` left no figure for this in
[findings](findings.md).

## Before it can be built

(Since: the translator chooses by stage and the picture is shown draw by draw, [num-card](findings-num-card-2026-12-23.md); the
rest is in [the brief](brief-numbered-tables-2026-12-23.md), with what a second reader found: the prototype's own miss path,
with a lock, leaves about 5 ms of the saving if every placed view is new, and the new counter cannot say how many are.)

The translator choosing index tables for graphics alone; the identity region for direct tables; the versioned map with its retirement; the barrier
order compared, and the picture draw by draw in the replay; a run's figures from the stats line. The prototype never gives a slot back.
