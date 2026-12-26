# Where the memory is (22/12, claude/ram-next: logs and code, no game run)

Goal: the whole game on a 16 GB PC without paging, which leaves the process about 11 GB.

**Sources.** The newest memory census is `mem077-x-1219-0116` (19/12, quick build of the VODKA port branch, Series X,
1440p, ray tracing through the host's DXR, no frame generation; `VICTORY_MEM_CENSUS=1 VICTORY_RAM_LEDGER=1
VICTORY_ALIAS_CENSUS=1`; last address walk, under two minutes after the start). It is older than the calm trim of the
spare send, scratch and upload memory (the same night). The 36-minute session of 20/12 gives totals only
([findings-session-growth-2026-12-22.md](findings-session-growth-2026-12-22.md)). No newer log in the data folder has
a ledger or a census line.

## The table (19/12, Series X, MiB)

Process at the walk: private bytes 23,468 (end of the series), private working set 11,327, working set 19,900. The walk
sums to 22,691 committed and 11,439 resident in private memory, so it accounts for the private figures to about 1 GiB.
"Resident" is the page table's valid bit.

| Holder (private memory) | Resident | Committed | Whose |
|---|---|---|---|
| Private allocations of 256 MiB and more outside the next rows (the title's heaps, the write-combined heap) | 3,690 | 5,654 | the title's console budgets |
| 1 GiB reservations: the heap of ours (mimalloc, 1,867 committed) and the driver's | 4,108 | 4,242 | split below |
| NT heap segments (15.8 MiB each): the process heap, which the driver and the runtime use | 618 | 629 | driver and runtime [inf] |
| PC memory mapped for the card, named "upload" | 1,009 | 2,516 | ours and the driver's: the name is wrong, see below |
| PC memory mapped for the card, "shared" (write-back): the CPU sides of title buffers kept on the card, the relay | 984 | 984 | ours, read by the landing merge |
| The pool of title copies in PC memory | 375 | 375 | ours |
| Card memory the CPU maps (BAR) | 131 | 161 | card, not RAM |
| Write-combined with no maker, partly touched | 436 | 1,152 | driver |
| Write-combined with no maker, never touched: the commit charged for card memory | 0 | 6,630 | card: the picture |
| Small private allocations (stacks among them) | 88 | 348 | mixed |

| Not private (shared or file-backed) | Resident | Committed | What |
|---|---|---|---|
| Mapped views below 1 TiB | 8,218 | 9,824 | one view of 8 GiB and 71 small ones, **not identified**; the resident figure likely counts the same memory several times (below) |
| Programs and libraries | 261 | 725 | |
| Mapped files (the shader store's immutable snapshot, 190) | 190 | 198 | ours, the system can drop it |

The heap of ours (mimalloc): 1,867 committed, 2,388 at its peak. Its live blocks of 1 MiB and more are 715. **The
largest is the title's resident sound bank**, 401 MiB on Series X and 251 on Series S (the block no census had traced
since 3/12; the log itself says "audio memory for the title from our allocator"). [code] The title's audio set-up
(`0x141e74390`) adds up the sizes of the sounds not marked virtual and takes that much through `ApuAlloc` at once
(its wrapper `0x1443a6110`; the block's stack is `0x1443a612b` under `0x141e74625`). Its size follows the content, with
a smaller variant per entry on Series S: no budget to tell smaller without changing what is heard. Blocks of 64 and 30
MiB are not identified, and the 1.1 GiB in blocks under 1 MiB no count splits.

So, resident: the title's about 4.0 GiB (heaps 3.6, the sound bank 0.4); the driver's and the runtime's about 3.2
(the reservations without our heap, the NT heap, their write-combined) [inf]; ours at most 3.7 (our heap without the
sound bank, PC memory mapped for the card). The private memory resident is already at the goal's 11 GB, with the
shared pages still to be added; the commit (23.5 GiB) is far above it, some 7.7 of that the charge for card memory.

**The 8 GiB view is not identified.** It was 8,111 MB valid a minute after the start and 1,158 MB weighted by share
count, with none at share count 0: every valid page stands at the cap of 7. The small views had the same ratio a walk
earlier (1,540 MB valid, 220 weighted). That is what memory mapped many times looks like, not a file mapped once, so
the 8,218 MiB resident of the row above likely counts aliases and the working set with it; how many physical bytes lie
under it is not known. The process's low shared commit (157 MiB) does not show that it is a file either. It is not the
title's physical pages (their ledger had 77 MB committed), and no mapping call of ours found in the code is of that
size. The census now prints such a view's base and protection, to set against the log's lines of reservations and
views; whether that names it is not known until a run.

**The census named too much as ours.** It remembered an allocation's base when a buffer of ours was mapped there and
never forgot it. In the walk, 537 MiB stood under the ray tracing instance index, whose live buffers were 65,536 bytes
by its own line; and the PC memory under our names (3,875 committed) was more than the card's whole non-local use
fifty seconds before (2,569). Its line of makers credited everything ever made at a base to whoever used it last (1,790
MB made by the instance index, which had uploaded some 15). Fixed here: a buffer leaves the makers when it is destroyed
(`ID3DDestructionNotifier`), a piece of a pool block as well as a committed buffer, and what was made is counted by
maker. Mapped files are now named below 1 TiB too (our allocations lie there on this PC). Still approximate: where the
driver puts several buffers in one allocation it carries the last maker's name while any of them lives; and a block a
pool keeps with no piece taken is now unnamed (the pools' line "blocks of windows and copies" counts the empty ones).
Only with `VICTORY_MEM_CENSUS=1`.

## What grows in a long session

From the player's log of 20/12 (36 minutes; [findings-session-growth-2026-12-22.md](findings-session-growth-2026-12-22.md)),
first minute to the last minutes:

| | from | to | rise |
|---|---|---|---|
| Commit of the process | 21.0 GiB | 26.9 GiB (the highest) | 5.9 GiB |
| Card (charged to commit byte for byte) | 7,983 MB | over its budget of 11,562 MB | about 3.5 GiB |
| The stream pager's committed title memory (its own line) | 1,735 MB | 2,641 MB (2,797 at most) | 0.9 to 1.0 GiB |
| Not attributed | | | **about 1.4 GiB** |

So the card explains about 3.5 of the 5.9 GiB, not the whole growth, and the pager's line about 1 more. The rest is
open: the heap of ours and the driver's private memory were not measured in that session. Non-local D3D memory flat at
2.6 to 2.8 GB only says that our D3D buffers in PC memory did not grow. The figures are not of one instant and the card
is only known to be over its budget, so the split is good to some hundreds of MB. The title's streaming budget (6,236
MiB on Series X) is not to be told smaller: in its code a lower budget lowers the levels drawn where it binds
(claude/session-vram, `0x142479690`, `0x143e45000`).

## Ranked plan

No cut here is both safe by the code and provable on the processor, so none was built.

| # | What | Predicted | Frame time and risk | Verdict |
|---|---|---|---|---|
| 1 | Render targets the title lays on the same memory share card memory | estimate, not shown: up to about 1,040 MiB of card memory and of commit on Series X, 550 on Series S; 0 of RAM | aliasing barriers and a first write at each change of owner, not measured; a wrong one is a wrong picture | possibly the largest one left; needs an overlap count, then the card |
| 2 | Driver memory of idle pipelines (3,165 alive, 1,377 not bound for 60 s) | up to about 750 of RAM (0.54 each, claude/ram-cuts) | a draw whose pipeline is being made again is dropped | not a cut |
| 3 | The NT heap as a segment heap (manifest) | 618 resident is the holder; the share it gives back is not known | the driver allocates from it on the list threads | no number: not built |
| 4 | Commit the title asks for and never touches | about 2,000 of commit not resident in five of the title's allocations, one of 563 never touched; 0 of RAM | a fault at each first touch, and every reader of ours must allow it | rejected before (claude/ram-title, 3) |
| 5 | Geometry heaps' free space after 36 minutes | 392 of card memory | smaller heaps mean more `CreateHeap`; no trace of which chunks were live | not built (session-vram) |
| 6 | CPU sides of copies not read for 30 s | 102 | none | rejected (claude/ram-cuts) |

**Row 1, the number that was waiting.** [vodka-ports.md](vodka-ports.md) refused VODKA's alias pool until
`VICTORY_ALIAS_CENSUS` said more than 500 MB. The 19/12 runs had it on and nobody wrote it down:

| | host copies of targets | title pages under them, counted per target | distinct |
|---|---|---|---|
| Series X (649 textures) | 1,930 MiB | 18,887 (1,180 MiB) | 8,683 (542 MiB) |
| Series S (641 textures) | 966 MiB | 8,757 (547 MiB) | 3,755 (234 MiB) |

Sharing wherever the title's targets share pages would save 1 - 8,683 / 18,887 = 54 % (Series S 57 %): about 1,040 MiB
(550) **if** host bytes shared in the same proportion. That is an estimate and not a bound, and it does not show the
500 MiB the pool was to be refused under. The count is by 64 KiB title page, so targets packed on one page without
overlapping count as shared; two that do overlap may still have to keep their own host memory (another format reading
the same bytes, or both alive at once); and host sizes are not the title's (1,930 MiB of copies for 1,180 MiB of title
pages). So the census does not refute the pool and does not establish it. What would: a count of overlaps by byte range,
with the formats and the lifetimes that allow sharing; then the proof of the barriers, which is work on recorded frames.
The layer's alias copies ([findings-watts-2026-12-22.md](findings-watts-2026-12-22.md)) carry contents from one of
these targets to another today; with the two on the same bytes such a copy needs a way round, which that proof has
to include.

**For the RAM goal** the next step is a count, not a cut. A census run on this build names the live holders and says
where the 8 GiB view lies; a long session with the census on would split the 1.4 GiB of growth not attributed above,
and `E-GPU-MEMORY-OWNERS` of a long session says the card's side. After that, the unsplit 1.1 GiB of small blocks in
our heap wants live bytes by size class. The sound bank is read by the title's mixer and our decoder, so it is neither a
copy nor a cache: it stays.
