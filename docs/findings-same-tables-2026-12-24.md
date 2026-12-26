# Tables the title makes again with the records it had (claude/same-tables, 24 December 2026)

No game run, no card, no build. Read: two recorded street frames (19/12 standing, 24/12 turning) as host commands, descriptor
heap and memory, the translator's metadata of their programs, and the title's setter and flush through the decompiler.
Marks: [code] read, [data] counted here, [inferred] arithmetic.

**Verdict: no patch of the title. Nothing is built.** At most 1.7 to 2.8 thread ms of the list threads turning (1.05 to 1.7
standing), 0.05 to 0.27 ms of p95 by the model: under the 3 thread ms asked for and under the noise of an in-run A/B
[inferred].

## The first count was wrong

It said 3,369 of 15,661 new tables a frame turning equal the one before, and a setter hook was written on that. It compared
our descriptor heap alone. With `VICTORY_ROOT_CBV` (on) a promoted constant buffer is a **root view**, its title slot is
marked as the table's and never mirrored into our heap [code]: the constant buffers were not compared at all. 1,963 of the
3,041 pixel tables whose heap entries stand have another constant buffer [data].

## Counted [data]

Per title draw, stage and table: the table word against the one before in the same host list; then the entries in our heap;
then the root views of the promoted constants (which register is which table's: a register that changes while a table's word
stands is not that table's). Control: tables kept by the title under the same pipeline resolve to the same addresses, 729.5
of 729.5 a frame turning and 376 of 376 standing (pixel). A frame, pixel stage; in brackets with the same shader as before:

| | turning | standing |
|---|---:|---:|
| new table | 5,747 | 3,684 |
| reads entries the one before did not | 634 | 515 |
| textures or buffers in our heap differ | 2,072 | 1,406 |
| those stand, **a constant buffer differs** | 1,963 (1,270) | 1,026 (721) |
| those stand, constants equal too | 640 (563) | 368 (300) |
| those stand, no constant read from the table | 438 (423) | 368 (351) |

- Mesh: 3 of 7,966 new tables equal turning, 1 of 4,715 standing. Compute: 36 of 1,674 and 57.5 of 1,813, nearly all after
  another shader (the pipeline marks those, not the setter).
- The unequal constants are proved by two addresses in the copy of the title's memory (1,270 of 1,270.5 and 721 of 721): not
  scratch copies of the same bytes.
- Equal **bytes** at another address, of those 1,270 turning: 319 when 256 bytes are compared, 571 at 64, 724 at 16 (the
  blocks' sizes are not in the data; their spacing is mostly 128 to 640 bytes). Standing, of 721: 101, 283, 404. A compare of
  bytes in the title is not exact and was not considered further: a table kept that way still points at the old block, which
  the title may rewrite or free after the compare.

## Gain [inferred]

The most a setter patch could reach is every equal table with the same shader of the stage: 989 tables and 2,719 records a
frame turning (654 and 1,550 standing). This takes the tables with no constant read as reachable too (the mark would have to
come from a constant the shader does not read; not shown). Price ([cpu-tables](findings-cpu-tables-2026-12-22.md), bench
shares scaled to the 55 thread ms of `State::tables` in the game's profiles): 0.77 us of bookkeeping and 0.2 us of slots a
table, 0.27 us a record (0.675 with every per-record part of its table added). Turning 1.7 to 2.8 thread ms, standing 1.05 to
1.7. Less what a kept table still costs, less whatever another mark makes anew, less the hook's compare at every set on the
recording threads. At 0.05 to 0.095 ms of p95 a thread ms ([said-lists](findings-said-lists-2026-12-22.md), upper bounds):
0.05 to 0.27 ms.

Not measured: the price of these small tables in the game, and which of the equal ones this setter made.

## What the title does [code]

The by-address setter of a constant view writes the slot's record and marks the stage's table dirty at every set, without
comparing; the flush then takes and fills a new table. That part of the first reading holds.

## The hook that was written, not joined

`VICTORY_SAME_TABLES` (a detour that takes back the setter's mark when the slot's record did not change), never compiled:
`D:\VIctory-data\lab\code-only\same-tables-hook-rejected.patch`; its facts in `D:\VIctory-data\rea\same-tables\facts.toml`,
not to be added to `title.toml`. If it is ever taken up: its count of taken marks is one atomic all recording threads add to
(make it per thread), and a table it keeps also keeps the other slots' records as they were copied, so a view the title
rewrites in place mid-list would reach the card later than today [inferred, not shown to happen].

The recount: `python -B recount.py <t|r> <recording folder>` in `D:\VIctory-data\lab\same-tables` (outside Git).
