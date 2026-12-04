# Design: list translation from 22 us a draw to 8 to 14, and what that buys the frame (4/12, claude/list-design)

Offline work only: the owner's play log, the release CPU samples and the trace of `spinpf2-1204-0110`, the title read with the
decompiler, and two probes added here (`examples/miss_chain_bench.rs`, `examples/heap_limits.rs`). No game run, no code change in
the layer. Marks: [seen] a number read from data in this task, [code] read in the tree, [title] read in the title's code
(addresses are in the notes outside the tree, section 15 of the title notes' index), [bench] measured by a probe here, [model]
arithmetic, [guess] no measurement behind it.

## 1. The question and the short answer

List threads spend 92.8 ms of CPU a frame translating about 4,100 draws (6,600 work commands): 22.6 us a draw, 14 us a work
command [seen: median band of the spin trace, 93 ms; the slow band is 131]. The goal asked for is 25 ms (6.1 us a draw).

- **The cost is dependent cache misses, not instructions.** A record of a table takes about 0.55 us in the live profile. A chain of
  eight dependent loads over a working set of 1 GB, with six other cores streaming, takes 0.86 us a record in the probe; the same
  chain handled level by level across the 12 records of a table takes 0.19 us [bench]. Bringing the chain from eight to four
  levels and handling it by level together gives 0.10 us a record: the number the 25 ms target needs.
- **A design that reaches 25 ms does not exist in the evidence.** The floor is about 30 ms: 32,000 driver calls a frame at 0.4 to
  0.8 us (13 to 26 ms), the walk of the words (3 ms) and the per-list close (7 ms) [model, from phase 2 of the translation notes
  and the profile]. Steps A to E below take 37 to 61 ms off, so 32 to 56 ms remain: even the optimistic end stays above 25.
- **What that buys the frame is 1.1 to 3.7 ms, about 2 ms by the central price.** The slopes measured are 0.014 to 0.06 ms
  of frame for each ms of list CPU, and 0.7 ms for each logical CPU freed (a trace of `VICTORY_BURN`); 37 to 61 ms is 1.7 to 2.8
  logical CPUs on a 22 ms frame. That is a necessary part of the 5.6 ms between 22.3 and 16.7, not the whole of it. The rest is
  the rest of our CPU and the title's (readers 0.83 CPU, the title's wake traffic 1.3 CPU, 7.5 ms of the card's idle that is ours by card-gaps) and the card itself, which is above 16.7 ms alone while spinning.
- **Order:** counters (no behaviour), then a staged walk of each table with the table named by its allocation (no semantic
  change), then one line a record, then constants out of the tables. Each step has a gate that needs no game, and a stop line.

## 2. Where the 92.8 ms are now [seen]

Release exe of main under a CPU trace (`spinpf2-1204-0110`, spinning, 51,814 samples of the list threads, symbols from the build's
pdb; inclusive time of a function over all its lines; leaf names of the samples are not reliable (inlined and split code of the
profile-guided build), the names of the `victory_gpu` frames are). The older profile `uswide-1203-1334` gives `State::tables` 61 ms of 94 (65 %): the same order; how the build folds binding into the table pass differs.

| function (inclusive) | ms a frame | share | note |
|---|---|---|---|
| `State::bind_inner` (all binding of a draw) | 73.6 | 79 % | of it `State::tables` 50.4 |
| `State::tables` | 50.4 | 54 % | one pass over a table's records, per table 6 us at 8,000 tables |
| `ListViews::build` (with `make_twinned` 10.5, `buffer_srv` 5.9) | 11.3 | 12 % | the views of a list, made once a recording |
| `readable` / `readable_now` | 9.2 | 10 % | bringing a view's resource up to date |
| `heap_textures` (the texture pass in the lists) | 8.6 | 9 % | the claude/spin-tail subject |
| `close_bookkeeping` + `list::close` | 7.2 | 8 % | once a list: 228 lists a frame |
| `card_fill_at` | 6.5 | 7 % | the constants' copy to the card, 5,000 a frame (8,900 more answered by one made before) |
| `shadow::lookup` / `find` | 6.3 | 7 % | host copy of a title buffer |
| `relay_card_back`, `Summary::of`, `refresh_front` | 4.6 + 1.9 + 3.6 | 11 % | per list |
| allocator calls (mimalloc, by any caller) | 9.4 | 10 % | no caller above 0.7 ms: diffuse, no piece of its own |
| mutexes of slots, `keep_swap`, `Light::guard` | 2.0 + 2.1 | 4 % | uncontended; first touch |

Shares overlap (inclusive). What is not in the table is the mass: every function above is a few hundred cache lines a draw.

## 3. What the title repeats and what it does not [title]

- A descriptor table is **written once, at a fresh address, never edited**. A flush (the title's step before a draw) looks at four
  table slots; a slot whose cached table pointer is non-null emits that pointer again with no work; only a slot the title
  invalidated gets a new table (a bump allocation of the layout's size, then the filler). So consecutive draws repeat a table
  pointer, and nothing repeats a table address across frames except the ring that recycles memory.
- The filler copies one 32-byte record per entry from a per-thread array of 2,048 entries (persistent objects), by a **layout
  record** (which entries, at which offsets: a title-lifetime object). The records of persistent entries (class C: textures,
  buffers) are the same bytes every time the entry is used. Entries of the two constant classes are remade when the title
  marks them dirty: class A allocates a block (16-byte alignment), copies the constants (128 bytes in four stores, else a
  memcpy) at flush time and makes a placed SRV over it; class B (a constant buffer view over a base and offset the caller gave)
  makes a CBV; the second allocator of the notes (68 % of the views in the run `ti2`) is that class B maker's device call, not a
  second frame allocator.
- In the layer the table ring (`VICTORY_NATIVE_R2=2`, 8 MiB at the front of the heap, 16 slabs, a slab read again three presents
  after it was left) already makes every table: 10,900 to 11,300 allocations a frame in the owner's play log, 2.3 MB a frame
  (210 bytes, 6.6 records). The layer therefore **owns the moment a table is born and the moment its bytes may change again**.
- Counts of the translation notes that still hold [seen]: 92,000 entries in 7,200 to 8,200 tables a frame (constants 14,400,
  placed buffers 39,000, buffer objects 13,000, textures 19,000, unordered views 4,700); 95 % of the tables hold a constant,
  so 95 % are made afresh; 14,290 of 14,377 constant windows are unchanged between making and submission; two lists of 224 equal
  word for word at most (0 to 4 of 5,550 draws equal to a list of the 16 frames before); the table handle differs in 6,402 of
  6,496 draws of lists with the same bones.

How often one table's words change: **never** (write once). How often the same words recur in another table: the records of
persistent entries recur in thousands of tables a frame (74 % of the views made in a frame were made before, 17 % carry over
as a descriptor copy), the constants do not (78 % of the views made new are constant windows over the title's per-frame
pools). That split is the design's axis.

## 4. The cost model, measured here [bench]

`miss_chain_bench` (Ryzen 9800X3D, 96 MB shared cache, 8 cores and 16 logical; six thrashers on logical processors 8 to 13 stand for
the title's busy threads). Ns:

| probe | result |
|---|---|
| dependent read, 4 MB / 32 MB / 96 MB / 1 GB set | 12 / 20 / 48 / 93 |
| hash map of 12-byte keys, 1 M keys: hot / cold / cold with thrashers | 9 / 61 / 149 |
| a table of 12 records written by another core, read at once | 58 for the table (4.9 a record) |
| 12 records, chain of 4 loads, 1 GB, thrashers: one record at a time / by level | 4,345 / 1,174 (x3.7) |
| the same with chains of 8 | 10,351 / 2,314 (x4.5) |
| `CreateShaderResourceView` hot (earlier probe `driver_call_bench`) | 63 to 78; a CBV 5; `CopyDescriptorsSimple` of one 2.8 |

Readings, each tried against the data:
1. The reading of the title's table words by another core costs **0.6 ms a frame** (58 ns a table, 11,000 tables), not the 11.4 ms
   the profile gives `State::tables` as self time and the translation notes call "cold reads of the title's table words". The
   self time of that function is its inlined callees (a map of the table's key, the lists' state, the slot states), which the
   profile-guided build folds into it. Correction of the 4/12 line of tried.md, claude/list-cpu: the cold memory is behind the words.
2. 0.55 us a record in the live profile sits between chains of 4 and 8 loads with the thrashers on (0.36 and 0.86 us). The
   translation of a record is a chain of that depth [model; the structures on it, from the code: the list's map of views, the
   global table of views and its sharded lock, the shadow's found-table and buffer map, the resource's hosted state and its
   lock, the slot's lock and state, the card-fill map].
3. Every cache of the history was added **beside** that chain (a content key for views, a table memo, a persistence of views, a
   lookup of rests) and each cost a cold lookup of its own; each was flat or worse. A step that replaces the chain, or visits
   all its records level by level, is a different experiment from all of them.
4. At 297 ms of CPU a frame on 16 logical processors **moving work to a worker removes nothing**; only removal pays. The
   descriptor made on a title thread (+3.0 ms) and the heap pass beside the recording show the same.

## 5. The pieces

For each: cost now, cost after, rules 1 to 3 of AGENTS.md, what contradicts it, the predicted gain (list CPU, then frame at
0.03 to 0.06 ms a ms [model]).

### A. Stage the records of a table (no semantic change)

- **What.** In `State::tables` split the pass over a table into two levels: first read all its words (one pass, the table is 1 to
  4 lines) and prefetch for each record the line the next level needs; then do the work (the view, the slot, the readable
  check). The same operations in the same order within a table; only the loads are issued together.
- **Now / after.** The part of the 50.4 ms that is the dependent chain: about 65 % [model], 33 ms. By level it costs 1/3.7 to
  1/4.5 of that in the probe [bench] (where the work between loads is 8 iterations; real code has branches the core cannot
  run past, so take the lower ratio): 33 to 9 ms. Gain **15 to 23 ms**; frame 0.45 to 1.4 ms.
- **Rules.** Same reads at the same time (translation), the submission's second look unchanged: 1, 2, 3 untouched.
- **Contradicts.** `TABLE_PREFETCH` (-0.57 ms) prefetched only the destination slots, not the source chains, so it does not
  decide this. The harness of claude/tables-inplace measured one thread **warm**: a loop whose data fits the core's cache shows
  little from staging, and the probe shows x2.6 already at 64 MB (inside the shared cache) and x3.7 to x4.5 beyond it.
- **Gate without a game.** Add the six thrashers to the harness of `State::tables` (the tables-inplace branch has the warm one);
  the step is worth building if the harness shows 2x or more on tables of 12 records. Stop if under 1.5x.

### B. Name a table by its allocation, not by its words

- **What.** The table ring stamps each allocation with a serial (a per-slab generation and the offset: a side array of 11,000 u32 a
  frame, written at the allocation call that exists). `State::tables` asks first "is this the table I made in this list" by
  (address, serial) in a small direct-mapped array of the list's state; only a miss hashes the words.
- **Now / after.** The key hash and the `fresh_tables` lookup are per emission, and a table is emitted for several draws:
  about 1 to 2 ms [guess from 11,000 tables, a hash of 6.6 records at 10 ns hot and a cold map get of 25 to 150 ns]. Gain **1 to 3 ms**. The title thread pays one store a table (11 us a frame).
- **Rules.** The serial changes when the slab is given back, so a table seen again is the same bytes; the submission's second
  look is unchanged: 1, 2, 3 hold. This is "fix where the state is born": the ring is where a table's content changes.
- **Contradicts.** `TABLE_MEMO` (flat): it keyed by the words and lived in cold memory; the serial needs no words. A cache of
  translated tables across lists is **rejected** by the census (an equal table recurs in 0 to 4 of 5,550 draws of the frame
  before), so B is a per-list skip only.

### C. One line a record, shared by all list threads

- **What.** A flat array indexed by the record's index, one 64-byte line each, written by whoever first needs the record and
  read by every list thread: generation, kind, the view's descriptor (32 bytes, the copy of what the driver made, which the
  probe `driver_call_bench` showed equal to the made one), the host copy's mark (`copies_mark`), the epoch at which the resource
  was brought up to date, and flags (texture, depth, twin). A record read is the line of the title's words, this line, and (only when the epoch is stale) the
  resource.
- **Now / after.** The chain of a record is about 8 structures [model]; with C it is 3 (title word line, record line, resource when
  stale): the probe's 0.86 us -> 0.36 us at depth 4 one at a time, 0.10 us with A on top. Per-thread maps (6 copies of the same
  record, each cold) disappear. Part of 11.3 + 9.2 + 6.3 + 3.1 + 4.1 ms (`ListViews::build`, `readable`, `shadow`, `view_at`,
  slot locks), about 34 ms inclusive of which half stays on a miss. Gain **10 to 15 ms beyond A**; frame 0.3 to 0.9 ms.
- **Rules.** The record's words are the title's immutable description (index + generation pin identity); what changes is the
  state of the resource behind it, kept as an epoch in the line, so rule 1 (looked at again at the submission) and rule 2 (the
  title's writes after the run) read the same sources as now. Rule 3 untouched (no byte moves). The card's descriptor depends on
  the host copy (a texture's levels, residency): the line carries the existing stamps (`copies_mark`, `persist_stamp`); a stamp
  that moved sends the record to the old path, so the old path stays as the fallback.
- **Contradicts.** `VIEWS_PERSIST`, `TABLES_FAST`, `LT_VIEW_CACHE`, `LISTED_LEAN`, `TWIN_COPY`, `FOUND_BIG` (flat or worse; section 4,
  reading 3: all were cold lookups added to the chain, per thread). `LT_VIEW_CACHE` was measured at -0.5 ms because 78 % of the
  views made are constant windows, which C leaves out (they are step D's). **Measure first:** count in the stats line how many
  distinct structures a record's path touches (a counter at each map lookup, hit and miss) and the share of records that are
  persistent entries (expected 84 % of 92,000). If the count is under 5 or the share under 70 %, C is not worth building.

### D. Constants by address, out of the tables

- **What.** A constant window is passed to the shader as a root descriptor (a raw root SRV, which wants 4-byte alignment, not a
  CBV's 256) at the address of the list's card fill, not as a table slot. The root signature gets one 2-dword parameter a
  constant slot the shader declares (the limit is 64 dwords; the title's own use of them is the first thing to count) [guess]. The table keeps the
  constant's slot in the title's layout and the translation ignores it. Then the 95 % of tables that hold a constant are
  constant-free, and a table is made once from persistent records (B, C): no dynamic slots, no fresh-table key, no CBV or twin
  made for a window (10.5 ms of `make_twinned`), no scratch chunk.
- **Now / after.** Now: the fresh-table machinery, the 14,400 windows (5,400 made new a frame), the twins, `card_fill_at` 6.5 ms.
  After: the card fill stays (the bytes must reach the card once: rule 3), coalesced where a fill starts where the last
  ended (1.8 to 2.5 ms of the 6.5, `list-cpu` entry), one `SetGraphicsRootShaderResourceView` (8 ns hot, bench) a window. Gain
  **8 to 14 ms beyond A, B and C**; frame 0.25 to 0.8 ms.
- **Rules.** Rule 1: the window's bytes are taken at translation and verified at the submission as today (14,290 of 14,377 equal).
  Rule 3: one copy to the card chunk, the same as now. Rule 2: unchanged.
- **Contradicts and risks.** (1) The card: constants read raw from a card copy cost the card nothing visible (`nz-p5`: busy
  +0 to +0.8 inside the spread of the bases; `PORT_CBV_CARD` +0.55) but a root SRV read has not been measured on a whole frame;
  the card is also above 16.7 ms alone while spinning, so a card cost of 0.3 ms eats the gain of the step. (2) Shaders that pick
  slots by number (`group.indexed`) and big tables with a constant inside stay on the old path. (3) `NATIVE_DRAW` M1, `PORT_CBV_CARD`
  and `TABLES_INPLACE` (+1.40 in `ti2`) are the closest history: all kept constants in the table, and `ti2` wrote straight to the
  shader-visible heap (write-combined, slower than the list's own heap and copy). D takes the constant out and keeps the
  list's own heap.
  **Measure first, in replay:** translate the capture's constants as root SRVs in the replay's host lists (the replay runs the
  card side) and compare card busy; the shader emit has the raw read (port 5). Stop if the card side adds 0.3 ms or more.

### E. Per-list fixed costs (the rest)

`close_bookkeeping` 7.2, `relay_card_back` 4.6, `Summary::of` 1.9, `refresh_front` 3.6: 17 ms, 228 lists a frame (75 us a list).
`Summary::of` walks the steps twice (a fused pass saves a third: 0.7 ms, already on paper). The lists are the title's and
cannot be merged without changing which list holds the fences (rule 2). Gain **3 to 6 ms** from one pass over the steps and
fewer allocations in `close` [guess]; not before A to D.

### Pieces rejected, with the reason found here

| idea | verdict | evidence |
|---|---|---|
| Persistent host heaps mirroring the title's heaps, updated from the write watch on a worker | **reject for tables**, keep the serial (B) | tables are written once at a fresh address (section 3): there is nothing persistent to mirror; `HEAP_WATCH` left 0.03 of 7.1 MB unread and the watch compares find 98.8 % unchanged in the persistent part; a worker adds no removal (section 4, reading 4) |
| Cache of translated table contents by address and generation | **reject across lists and frames**, accept as B inside a list | an equal table recurs in 0 to 4 of 5,550 draws of the frame before; the address has a generation (the ring's serial) but a table is used by one list |
| Bundles or reused host lists for lists whose words repeat | **reject** | the words repeat in 57 of 224 lists; the table handle differs in 6,402 of 6,496 draws; a bundle keeps its own commands and the root arguments that differ are set outside it (phase 2, design a) |
| Moving view creation off the list threads | **reject as a move, keep as C** | +3.0 ms when done on a title thread (`nk1-4`); a worker needs a core and there is none (297 ms on 16) |
| Lifting the 500,000-slot host cap | **cannot be done, and not the lever** | [bench] `heap_limits` on this card: tier 3, the driver reports 1,000,000 as the largest view heap; a shader-visible heap of 1,048,576 is refused (0x80070057), a CPU-only heap of 8 M is made. The tables now sit in the first 8 MiB of the heap (slots under 262,144), so they are not the ones above the cap; after D the dynamic block can shrink to what non-constant fresh tables need and the title's slots below 1,000,000 are mirrored |
| ExecuteIndirect merging of runs | **not before D** | 127 runs of 489 hold no table set; with D the tables are not set per draw (phase 2: 3 to 5 ms, 0.1 to 0.3 ms of frame) |

## 6. Order, gates and the sum

| step | needs | list CPU left (low gain / high gain) | gain ms | frame ms | gate before a game run |
|---|---|---|---|---|---|
| 0 counters | stats line only: structures touched a record, share of persistent records, tables emitted a draw, serial hits | - | 0 | 0 | none (read in the next run that happens) |
| A staged walk | harness with thrashers | 78 / 70 | 15 to 23 | 0.45 to 1.4 | harness x2 or more |
| B serial naming | the ring's side array | 77 / 67 | 1 to 3 | 0.03 to 0.2 | unit test of the serial; counters |
| C record line | step 0 numbers | 67 / 52 | 10 to 15 | 0.3 to 0.9 | counters, harness |
| D constants by address | root signature budget, replay card time | 59 / 38 | 8 to 14 | 0.25 to 0.8 | replay card time within 0.3 ms |
| E per-list costs | after D | 56 / 32 | 3 to 6 | 0.1 to 0.4 | profile |
| **sum** | | 93 -> 56 / 32 (7.8 to 13.7 us a draw) | **37 to 61** | **1.1 to 3.7** (central 2.0) | |

The gains of A and C are not additive on the same bound (both cut the chain): the ranges above already allow for that [model].
One in-run A/B reads 0.3 ms of noise, so only the stack of A to C (26 to 41 ms, 0.8 to 2.5 ms of frame) is above it in one run;
read each step by the list CPU of the stats line (noise 0.3 to 0.8 ms of CPU) and the stack by the frame.

What would take list translation to 25 ms and is not in this design: fewer draws and tables from the title (its count is the
draw count the frame has), and fewer driver calls a draw (the 32,000 calls are 13 to 26 ms at hot prices).

## 7. What only a game run can confirm

- The frame price of a ms of list CPU while spinning (three slopes in this repo disagree by 4x; one A/B of A alone reads it,
  because A changes no behaviour and no picture).
- That the chain depth of the live translation is what section 4 says (the counters of step 0 count structures, not misses; a
  PMU trace of last-level misses would settle it: the trace tools here read ETW without counters).
- D: the card time of root-SRV constants on a whole frame, and the picture over a video (`absent.py`).
- Whether the records of persistent entries are 84 % of the entries in the spin (the census is of a street save).

## 8. Sources

the data dir's `profile/spinpf2-1204-0110` (`cpu.json.gz`, the scripts in its `tools/spintail`), the play log of 4/12 (ring counters), tried.md sections claude/list-cpu, claude/list-cpu2, claude/spin-tail, claude/card-gaps, claude/tables-inplace,
the notes outside the tree for phase 2 (`claude-phase2-xlate-findings.md`), the list driver (`claude-list-driver-findings.md`) and
the descriptors (`descriptors.md`, and section 15 of their index, which holds the decompiler reading of section 3 with addresses).
Probes: `cargo run --release -p victory-gpu --example miss_chain_bench`, `--example heap_limits`.
