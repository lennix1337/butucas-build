# Fewer bytes through the shared cache: the census and what it is worth (23 December 2026)

**A second reader (23/12):** the row of refreshes is wrong: most of its 21 MB are our own landings read again (median 5.1 MB equal and 2.2 MB
differing are counted by the stats line "landings in title memory looked at by refreshes"), so card-made bytes are about half of the 140 MB. "9 to 17 of 137 ms" is an
estimate for copied bytes at our rate, not a bound: lookups and scattered reads of the list threads are not in the census.

No game run. RTX 4070 SUPER, Ryzen 9800X3D. **Verdict: nothing built in the layer.** At the rate we copy (about
140 MB a frame through the processor's caches) a memory-bound neighbour takes 7 to 14 % longer in a bench, not the 2.9
to 3.7 times of the unpaced probe of 22/12. No single cut left here is worth more than about 1.5 thread ms of the title's.

## The census, MB a frame

`python -I scripts/lab/bytes_census.py <data dir>/profile`: 297 diagnostics runs of 19/12 with `VICTORY_NATIVE_R2=2`
(diagnostics frames of about 32 ms; MB as the lines print it). "Cached" is what goes through our cores' caches.

| Thread | What | Read | Written | Cached | Who needs the bytes | How got |
|---|---|---:|---:|---:|---|---|
| land (4), relay | merge of fetched pieces: fetched, the copy's CPU side, title | 20 + 20 + 5 | 4.5 title + 4.5 copy | ~54 | the title's CPU, for what it reads; the card made them | counted: 4,902 pages of 4 KiB, 3,159 with a new byte |
| submit, wide | refresh: title memory into the copy's CPU side | 21 | 21 | ~43 | the card; the merge holds the copy as reference | counted (39 runs print it) |
| heap-sync, views | the heaps' records compared with those last seen | 9 title + 9 ours | changed records | ~18 | 1,800 new ones a frame are mirrored; many more are left to draws | counted: 278,000 records looked at, 32 B each (the line's "16 MB read" also counts slots it skips) |
| submit | the send's take: CPU side into upload memory | 11.5 | 11.5, write-combined | 11.5, nearly all already cached | the card | counted |
| list (6) | the title's 80,000 records of 32 bytes; call words; host descriptors | 2.6 + 2 to 3 | 2.6 write-combined | ~8 | us | records counted in a recorded frame, rest inferred |
| views, aside | heap pass over some 70,000 slots | 4 to 9 | | 4 to 9 | us | inferred |
| submit, wide | title bytes under flights' writes | 0.5 to 1 | 0.5 | ~1 | the card | counted: 113 pages |
| all asking | the write watch: 266 askings over 1 GB | ~2 of page tables | | ~2 | us | inferred from the range |
| send | `ExecuteCommandLists` | the driver's | | not known | | no line counts it |
| dstorage | zlib and BCPack, in and out | not known | not known | | card (textures), title (the rest) | no record holds the bytes (`VICTORY_DSTORAGE_STATS` never on) |
| apu, xma | audio | small | | | | not counted |
| any | zeroing; snapshots | ~0 | | | | staging zero-fill is off; snapshots 0.0 ms with a card side |

Besides: the card writes the 20 MB of fetched pieces into PC memory and reads the sends from it, and reads another
7 MB a frame over the bus (bus census). That is memory traffic, not our caches.

## The bench: what bytes on other cores cost a neighbour

`<data dir>/tools/traffic-probe` (`main.rs` copies and compares, `real.rs` the layer's own `safecopy` routines): four
title-like threads (pointer chase, 4 x 22 MB) on four cores, four threads of ours on the four others, paced; cycles a
step against the same four spinning with nothing to move, in the same round. Medians of 25 (copies) and 17 (real) rounds,
other work on the PC in the second; "MB" is source bytes a frame, and a copy or a compare moves twice that.

| source MB a frame | 40 | 80 | 160 |
|---|---:|---:|---:|
| copy, run of 25 rounds | | 1.07 | 1.12 |
| copy, run of 17 rounds | 1.06 | 1.14 | 1.26 |
| heap compare (`safecopy::changed`) | 1.05 | 1.10 | 1.21 |
| the same with `prefetchnta` | 1.04 | 1.09 | 1.14 |
| landing merge (`merge_newer`, nothing new) | 1.03 | 1.06 | 1.16 |
| the same with `prefetchnta` | 1.05 | 1.06 | 1.15 |

With 4 x 12 MB neighbours the spread is too wide to read (quartiles up to 2.5). The footprints are not the title's.

**For the title's 137 thread ms against 98** (inferred, an upper bound): all our copy bytes are about the 80 MB column.
If they vanished, a neighbour that only waits for memory would need 6 to 12 % less time, 9 to 17 ms of the 137. The title is
not only that, and our threads also hold working sets in the L3 and share cores; neither was split here.

## The three largest, and the hop that is one too many

| | Hop | Exact form without it | Bytes saved | Title ms, at most | Verdict |
|---|---|---|---:|---:|---|
| merge | 1,743 of 4,902 fetched pages (36 %) hold no new byte: whole 64 KiB pieces come back | the compare says which 4 KiB differ | ~14 | 1.2 | built before as `VICTORY_RELAY_SUBPAGE`, live NO-GO (fetch waits 1.6 to 15.3 ms); not reopened for this gain |
| refresh and send | title -> CPU side -> upload -> card: two processor moves | the refresh stores into both at once | ~0 cached: the second read is of lines just written, the store is write-combined | ~0 | rejected: it saves memory traffic, not what the neighbour loses |
| heap records | 18 MB compared to find 1,800 records to mirror | the title's six record stores say which slots (`VICTORY_PORT_DESCRIPTORS`, built): 96,000 slots, not 278,000 | ~12 | 1.5 | not exact yet: its run of 5/12 found one view record no hook had marked, writer unknown |

`prefetchnta` in the two assembler routines (exact, four instructions) is rejected: under 1 % at the rates of the census,
inside the spread, and the heap compare's own thread ran 9 to 38 % slower alone (3 passes, 15.8 to 16.8 against 18.0 to
26.9 GB/s).

## Next

1. The writer the port missed: one diagnostics run with `VICTORY_PORT_DESCRIPTORS=1`; then a seventh site, and the scan goes.
2. Not measured by anything yet: streaming's bytes (`VICTORY_DSTORAGE_STATS=1`), and why some 16 MB of heap pages are written
   a frame for a few thousand to 27,000 changed records (a count of 4 KiB parts with no changed record).
