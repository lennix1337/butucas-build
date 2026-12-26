# The legacy multiply counted by site: 0 times infinity or NaN, and the sign of a zero (24 December 2026)

RTX 4070 SUPER, the recorded street frame (`r1219b`, two title frames), replay only, no game run, no timing. One frame:
what never meets a case here may meet it on another.

## The answer

- **A multiply with no guard is not safe over the whole frame.** 74 programs with a legacy multiply met 0 times infinity
  or NaN: 34 compute, 18 mesh, 22 pixel, no vertex, at 313 sites. Two of the three fog gather programs are among them.
- In one replay of the two frames: **7,656,758 lanes of 0 times infinity and 62,373 of 0 times NaN**, of 6,075,666,668
  lanes that ran a legacy multiply.
- A plain product is -0 where the console has +0 in **110,419,638** lanes. In 103,011,548 of them the sum behind it
  differs too (no addend, or an addend of -0). The multiply-add with the hidden +0 keeps the console's sign here.
- What this does not say: whether the NaN of an unguarded product reaches the picture or a buffer. A hit is a place
  where the two forms differ, not a visible fault.

| stage | programs with a legacy multiply | ran it | with a hit | sites | sites run | 0 times inf | 0 times NaN | -0 for +0 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| compute | 672 | 323 | 33 (34) | 623,344 | 26,696 | 5,655,691 | 62,373 | 63,626,196 |
| mesh | 183 | 172 | 18 | 22,273 | 15,448 | 1,488,293 | 0 | 32,137,528 |
| pixel | 291 | 171 | 22 | 116,551 | 27,707 | 512,774 | 0 | 14,491,171 |
| vertex | 81 | 30 | 0 | 1,536 | 783 | 0 | 0 | 164,743 |
| all | 1,227 | 696 | 73 (74) | 763,704 | 70,634 | 7,656,758 | 62,373 | 110,419,638 |

The counts are the third loop's. In brackets: programs with a hit in any of the three loops (one compute program hit
one lane in one loop only). The three loops' totals differ by under 0.01 % (NaN lanes 62,391, 62,389 and 62,373).

## What makes the infinity or NaN

A second replay looked at every register the 73 programs write and found the operation that first made the bad value.
By site (313):

| sites | lanes | the value |
|---:|---:|---|
| 145 | 6,406,526 | `v_rcp_f32` of a number the program computed that is 0 (products, sums, joins of loop values; one an image's alpha) |
| 61 | 501,921 | `v_rcp_iflag_f32` of a byte field of a dword of a raw buffer: an integer 0 |
| 4 | 2,371 | the same of another integer (a constant buffer's byte, a `R32_UINT` view) |
| 54 | 792 | `v_rsq_f32` of screen derivatives that are all 0 |
| 6 | 62,364 | `v_rsq_f32` of a zero vector in groupshared memory (all the NaN hits but 9 come from these) |
| 6 | 25,560 | `v_rsq_f32` of a zero vector read from a texture or image |
| 22 | 711,177 | `v_rsq_f32` of a zero vector otherwise (mostly values behind images and raw buffers) |
| 10 | 9 | a NaN bit pattern already in groupshared memory |
| 1 | 3,185 | `v_log_f32` of 0 (-infinity) |
| 1 | 2,138 | an infinity in a constant buffer |
| 3 | 3,088 | not traced: a literal infinity, and one lane once |

So most are the title's own `x / 0` and `normalize(0)` with a 0 weight behind them: what the console's rule is for.
The formats of the views that the loads read are in the file of origins (outside Git).

## What is not known

- **531 programs hold a legacy multiply and never ran it** in this frame (349 compute, 120 pixel, 51 vertex, 11 mesh),
  and 622 more ran it without a hit. Of the first nothing is known.
- Three programs of the frame were not counted: one whose new translation the recorded root signature refuses (the
  replay ran the recorded code), two the translator refuses.
- A pixel program with the counters writes a view, so its depth test runs after it: pixel counts hold covered pixels the
  game never shades. They are upper bounds. Helper lanes are counted apart and had no hit.
- `xlate` alone leaves out 271 vertex and pixel programs of the frame: the programs linked from pieces are in no file of
  the title. Their containers were taken from a book of kept shaders (`known-shaders.bin`) into a private copy of the
  capture's `containers` folder. 7 of them hold a legacy multiply. Earlier whole-frame sets ran them as recorded.

## How it counts

`VICTORY_LEGACY_MUL_COUNT=<view heap slot>` (diagnostics, off unset) makes every guarded legacy multiply add its cases
into a raw view at that slot; `VICTORY_REPLAY_MULCOUNT=<slot>,<MiB>,<file>` gives the replay that buffer in every view
heap and writes it after each loop, with a table of what each slot holds. Both name the slot, which the capture must
not use. `VICTORY_LEGACY_MUL_BIRTH=<hashes>` adds, for the programs named, a count at every register written that
receives an infinity or a NaN. No root signature changes. The sites' table is written by `xlate` beside the set
(`mul-sites.tsv`, `mul-ir`): such a set is for the replay alone.

Checked with a made program that meets each case (0 times infinity, NaN times 0, -0 with and without an addend that
keeps it, a narrowed lane mask, and the finite cases): every count was the expected one. Compute only; the pixel
program's helper path and the trace of what makes a value (`_BIRTH`) were not run on a made case. The ten counted batches gave the picture of the guarded set, byte for byte.
Instrumented, the 1,227 programs are 3.1 times the size: ten batches, 14 to 17 GB of private memory each.

Files, outside Git: `D:\VIctory-data\pc-game\mul-count` (`out\programs.tsv`, `out\sites.tsv`, `out\hit.txt`,
`out\origins.tsv`, `out\slices`, `out\never-ran.txt`; the scripts beside them).
