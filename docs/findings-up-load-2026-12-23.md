# The price of the card reading the index of a title record (23 December 2026)

Replay only, no game run. Recorded frame of two title frames (r1219b), RTX 4070 SUPER, 1,359 programs retranslated by this
tree. Index tables (`set_index_tables`) with an identity buffer (`--index-identity`), so every arm reads the same
descriptors. Card ms a title frame against the same frame with no index tables in the same run; three starts each.
Picture digest `eda64058` in every arm that ran. **The form is not shown exact**: textures differ ("Exactness" below).

| Form | card ms | runs |
|---|---:|---|
| 4-byte index, 16 to a line, on the card, every program (the form priced before) | **+0.78** | +0.67 to +0.87, 9 runs in two modes; a second reader +0.75, +0.77, +0.79 |
| the same, the handle chosen by a select between the address's number and the loaded one (all ones: never) | +0.97 | +0.96, +0.97, +0.98 |
| the same buffer left in PC memory (upload heap) | +1.06 | +1.03, +1.11, +1.04 |
| 32-byte records (index in the first word), on the card | +1.71 | +1.84, +1.71, +1.69 |
| 32-byte records, in PC memory | +2.31 | +2.20, +2.49, +2.31 |
| 4-byte, **compute programs only** | +0.54 | +0.50, +0.56, +0.56 |
| 4-byte, mesh programs only | +0.16 | +0.11, +0.16, +0.21 |
| 4-byte, pixel and vertex only | +0.07 | +0.01, +0.11, +0.10 |
| 4-byte, **all graphics, no compute** | **about +0.2** | +0.28, +0.16, +0.13; second reader +0.24, +0.26, +0.21; third session +0.28, +0.22, +0.25, +0.25, +0.17, +0.21 (every program there: +0.72 to +0.81) |

## What the price is made of

- **The +1.46 of 22/12 is not reproduced: the same form reads +0.67 to +0.87.** That run is older than the replay's fix of
  23/12 (lists recorded while the driver still compiled); that this is the cause is inferred. It was already a 4-byte,
  packed buffer on the card, not the title's 32-byte records.
- **The load, or the handle that depends on it: not separated.** In the select arm the handle still hangs on the loaded
  number (it cannot be made before the load returns, and the driver may treat what it infers of a loaded number the same),
  so +0.97 does not say which of the two costs. What the code says: today's translation already picks every descriptor
  with a number computed while the program runs (the title's table address over 32, `heap_index`), so the DXIL gives up
  no constant index and no table range. What the driver does with either is not seen.
- **Reading whole records** would add about 1 ms (two to a cache line in place of sixteen). PC memory costs more, within
  one executable: +0.35 for the 4-byte index (0.69 on the card, 1.04 in PC memory), +0.6 for the records.
- **Compute pays most**: 0.54 of the 0.78, spread thin over the frame's 698 compute passes (no program above 0.1 ms).
- **Uniform per wave** (`WaveReadLaneFirst` on the loaded number): the device was lost. The cause was not isolated: the
  experiment left the stride lookup of waterfall loads in, and the translator can hold an address per lane (`smem`). Not
  an exact form as built; its price is not measured.
- **A root view of the index buffer** (or its address as a root constant) in place of its heap descriptor: not measured.
  It needs another root signature in every pipeline, which the replay cannot make from a recording.
- **One load a program for a constant offset**: not tried as an arm. `table_entry` emits a load at every `heap_index` call,
  the stride and view-address lookups included, and the arms count on the driver merging equal loads (not seen).

## Exactness: textures differ, and they differ as much between the base and a copy of itself

Textures the frame writes, each arm against the base of the same request (resident replay, `-B -m`). Raw counts: names
that differ from loop to loop inside the base are left out (62 to 93 a request), no others.

| requests | a copy of the base | every program | graphics only |
|---|---|---|---|
| 6, as recorded | 1 to 29 | 7 to 37 | 4 to 37 |
| 6, `--wait-all` (a full wait after every command) | 2 to 20 | 1 to 18 | 0 to 19 |

Over the twelve requests the three arms named 55, 54 and 55 textures, and only two names of the index arms never showed
in the copy (two 320x180 targets, once each). The builder's logs read 1 to 42 and a second reader's 9 to 34, against 2 and
3 for the copy in that reader's one request: a small sample of the same spread. So this frame's textures cannot settle a
change of this size. Full waits do not remove the difference, so it is not a missing barrier; the places shaders give out
with atomics change from run to run ([replay](replay.md), "Runs that differ"), taken to be the cause (inferred, the first
differing command was not looked for). **Before the processor side is built**, exactness has to be shown draw by draw from
one input (`--diverge <runs> --draws <text>` with `--shaders` and `--shaders-b`).

## The form that fits under 0.3 ms: graphics only

Index tables in the graphics programs, compute as today. Card about +0.2 ms (+0.19 the first three starts, median of
twelve +0.23). Of the host's table bindings in the frame 9,456 are graphics and 1,876 compute (counted). A share of
bindings is not a share of time.

**What it is worth, over what the set already has** (all inferred). The model of
[shape-cpu](findings-shape-cpu-2026-12-22.md), 30 to 35 thread ms of the list threads, predates the windows path of
[cpu-tables](findings-cpu-tables-2026-12-22.md), which is in the set and takes the draws' constant views out of that same
cost: up to about 7 thread ms in the game (4 to 5 of the whole bench). This form replaces most of that path, so the two do
not add: 25 to 29 by the share of bindings, less up to 7, leaves **about 18 to 22 thread ms**. By shape-cpu's slopes that
is **p95 about -1.4 ms net of the card's price, p50 about 0 (0 to -0.1)**.

What it asks of the processor side, none of it built:

- the translator choosing by stage (today the setting is for every program), a few lines;
- a host view a record at a fixed slot, and its number written in a buffer indexed like the title's ring, at the
  title's two table fillers (62,000 record stores a frame). Written in card memory (a GPU upload heap, or about 250 KB
  a frame copied), not left in PC memory: that costs about 0.35 ms more;
- an argument for that buffer's life. The title writes a ring entry again once told the list has run, and our lists may
  still be reading until then; an index indexed like the ring lives as the ring does only while every fence is told after
  our lists ran (`EARLY_SIGNAL` off, as the player has it), and every other way a ring entry is written again (a record
  rewritten before the submission, what `THIN_VERIFY` catches; a landing over ring memory) has to reach the index too;
- the card must not read the title's records themselves (+1.71 and more);
- hazards a table entry and the placed views, as in shape-cpu: unchanged, still the larger part of the work.

Lab: `D:\VIctory-data\lab\upload\idx.py` (translate with or without index tables, ask `pass.py` with the identity
buffer), `texsum.py` (textures of each arm against the first, from the resident replay's logs; arms `ul-base`, a copy of
it, `ul-idx`, `ul-igfx`). The 32-byte and PC-memory arms were a temporary change of the replay and translator, not
committed: the source is gone, its replay (`idx32-replay.exe`, `IDXF_UPLOAD=1` for PC memory) and its 32-byte programs
(`sets-idx32`) are kept there.
