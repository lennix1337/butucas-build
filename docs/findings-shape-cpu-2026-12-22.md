# The processor at p95: who uses the thread time, and which changes of shape would move it (22 December 2026)

(`scripts/lab/shape_cpu.py` and the bench arms `LISTBENCH_ARM` are on branch `claude/shape-cpu`, not in this tree. Written before a second reader had
looked at it; the fronts `claude/cpu-*` take it up from here.)

No game run. RTX 4070 SUPER, Ryzen 9800X3D, Series X, 1440p, DLSS Performance, no frame generation unless said.
Sources: the A/B phase lines of three runs of 19/12 (`quick` + `ab`, host ray tracing, camera turning, processor cycles of
every thread), flight records of 19/12 and 20/12, the samples of a trace of 1/12 (title threads), the recorded frame, the
list bench.

## The budget

Thread ms a frame, `python -I scripts/lab/shape_cpu.py budget <game.log>...`. "Thirds" are 2.2 s phases ranked by mean frame.

| Who | all (32.6 ms) | fastest third | slowest third |
|---|---:|---:|---:|
| title threads (with our hooks inside them) | 137 | 133 | 140 |
| list threads (6) | 102 | 97 | 106 |
| the driver's background compile | 38 | 11 | 56 |
| landing helpers + relay | 23 | 22 | 23 |
| the line + wide pool | 22 | 21 | 23 |
| views, records, aside, heap-sync | 11 | 11 | 12 |
| streaming and decompression | 8 | 6 | 11 |
| audio (decoder + mixer) | 6 | 6 | 6 |
| send, late-wait, others | 9 | 8 | 9 |
| **sum** | **356** | **315** | **385** |

Inside the title threads, by the samples of 1/12 (5.3 processors): 69 % the title's own code (flat: no function above 0.8 %
of those samples), 16 % kernel (wake, wait, `Sleep`), 12 % our hooks, under 1 % pause loops.

Slow frames in the flight records (span time, which includes preemption; median band / slowest 5 %):

| ms a frame | 19/12, 208 frames | 20/12, 1,350 frames (FG 2x) |
|---|---:|---:|
| interval | 28.6 / 95.5 | 29.2 / 46.4 |
| list threads | 107 / 236 | 81 / 157 |
| streaming readers | 16 / 50 | 12 / 81 |
| relay | 16 / 21 | 11 / 20 |
| line | 12 / 14 | 9 / 19 |

**At 60 fps it does not fit, even with a free card.** Title and layer work that comes once a frame is about 300 thread ms;
in 16.67 ms that is 18 processors of 16 (model: per-frame work taken as independent of the frame rate; thread time as
measured with 11 processors busy). To stay near today's 11 busy processors, about 120 ms has to go, and the title's
137 ms alone is 8 of them. No form below does that by itself.

**The busiest list thread is not twice the mean.** 19/12: 20.7 against 17.9 ms at p50, 35.3 against 32.0 at p95. Spreading
translation evenly can take at most about 3 ms off that thread. What does not spread is one long list (longest run of one
list that ends it: p50 8.0, p95 13.7 ms).

## Forms

### 1. The title's idle loops: closed

Pause loops are 0.7 % of the title threads' samples (0.04 processor), the lock that spins before it blocks 0.7 %, the
fence wait is parked already, job workers sleep without spinning (decompiled 19/12). `mwaitx`, which the loader turns into
`pause`, stands in one title function only (that fence wait). The 0.85 processor of kernel time is wake traffic, not a loop:
a patch to sleep has nothing to take.

### 2. Translate a list once and patch it: rejected on the census

`shape_cpu.py twins listing.txt` on the two recorded title frames: 556 of 685 host lists have a twin of the same shape, but
they hold 9,638 of 16,540 work commands (58 %), and **no** work command is in an identical list (root constants, tables,
root views and indirect arguments differ). A closed list cannot be patched, so every per-frame value would have to be read
through memory, and the walk of the title's words and records would stay. What a match could save is mostly the D3D12
calls (29 % of list samples), about 17 ms at best, for a new root layout in every program.

### 3. The card reads the title's own records: the one form with tens of ms, a loss while the card holds the frame

Arms in `State::tables`, test builds only (`LISTBENCH_ARM`), medians of five runs (`bare`: three), other builds running
beside; thread ms for the bench's 8,208 tables:

| arm | ms | against today |
|---|---:|---:|
| today | 41 (32 to 42) | |
| `records`: no view and no table made; each record looked up, resource brought up to date, constants filled | 16 (14 to 20) | -25 |
| `nofill`: the same without the constant fills | 11.6 | -30 |
| `bare`: only the tables' addresses (no hazard looked after; not reachable) | 1.6 | -40 |

`records` is what an exact form keeps at most (it has none of today's memos). Live, where the tables are 50 to 60 ms of the
102, the same share is about **-30 to -35 thread ms** (inferred).

**The card's price: +1.46 ms a title frame** (23.72 to 25.18, spread 0.16, picture the same). `scripts/lab/frame.py` on the
recorded frame, every program retranslated by this build, a side without and a side with `--index-tables` plus
`--index-identity`: the shaders read the same views through one more load, which is what reading the record costs as the
translator does it today (3/12, older frame: +0.8 to +1.1).
(23/12: with the mended replay the same form reads +0.78, graphics programs alone about +0.2: [up-load](findings-up-load-2026-12-23.md).)

What would have to be built: a host descriptor made once a view at a fixed heap slot, and that slot written into the
title's 32-byte record (the layer writes 12 of the bytes, `NATIVE_CONSTANTS` the other 20); the translator reading it (the
index-table path exists); hazards per entry as in the `records` arm. Placed views have no entry today (address and shape in
the record), and they are the largest family. `VICTORY_NATIVE_DRAW` is not this: it still built a table of indices a draw
and measured list -5 ms.

Worth, at the burn slopes of 19/12 (70 ms of list threads = +0.9 p50, +6.5 [3.1, 8.6] p95; taken as holding downwards):
the processor side gives p50 -0.4, p95 -3 (-1.5 to -4). The card's price gives back +1.4 at p50 and +2.6 at p95 (1 ms of
card = 0.95 p50, 1.8 p95). **Net today: p50 about +1 ms (worse), p95 about 0.** Not to be built now; asked again when the
card no longer holds the frame, with the load made cheaper first.

### 4. The driver's background compile: found, small to fix, size uncertain

The `D3D Background Thread`s took up to **110 thread ms a frame** (2 to 3.5 processors) for some 80 s of gameplay in the
runs of 19/12 that had made 1,600 to 1,800 pipelines at their start; 38 ms in the mean of all world phases, 56 in the slow third
against 11 in the fast one. Across 83 phases: +2.7 +- 3.2 ms of p95 and +0.9 +- 0.8 of mean frame per 100 ms of it (not
significant alone). They run at idle priority, so they take the second thread of busy cores. `claude/batch-1222` waits for
them in the preload, which covers the pipelines it knows; what is left is pipelines first seen in play (about 0.3 s of
processor each). The form: `SetBackgroundProcessingMode(DISABLE_BACKGROUND_WORK)` while in the world. Not built. A game run
whose pipelines are made in its own process carries this load.

### 5. The line takes the list it waits for, or a long list in segments: the records cannot size it

On the 19/12 record the line's waits that end at a list's end are 7 ms a frame, but the worst of them are the line at a
fence or the title not having submitted (one list started 0.4 ms after a call that came 14.6 ms into the "wait"). The
counters of `claude/line-takes` (built, not yet run) are the measurement. No figure is claimed.

### 6. Streaming readers in the frames that matter: a correlation only

Frames in which the readers used more than one processor (13 % of 1,558 frames of the records, 2.2 in the mean): interval
p50 33.4 and p95 47.6 ms against 27.7 and 35.6 in frames without, at similar list counts. Readers below normal priority was
flat in an A/B (spinab1), so their processor time is not shown to be the cause.

Not looked at: the line, the relay and the send thread as stages of their own.
