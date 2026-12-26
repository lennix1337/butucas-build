# What the title asks about the machine, and what our answers cost (claude/hardware-answers, 24 December 2026)

**No patch. The title asks little, and no answer of ours puts it on a path that is dearer than another path of its own at the same
picture: 0 ms a frame found (read, not measured).** The one question it branches on widely is the console type, and the other
branch is the smaller console's, with smaller pools, textures and distances. Read from the title's code (decompiler export), our
code and the logs; no game run, no build, nothing changed in the layer.

## The list

| The title learns | How | What it does with it | Our answer | Frame cost of the answer |
|---|---|---|---|---|
| Console type | a registry value, read by its own code | "is Series S" in 64 functions (73 call expressions in the export); two other readers (size of an address reservation, crash report). A number 1 or 2 made of it also picks data files and settings entries by platform | Series X (`VICTORY_CONSOLE=s` for the other) | none at this picture: see below |
| Logical processors and cores | one call at start | the logical count makes a mask of all processors and sizes the movie decoder's threads (at most 4); the core count is kept and nothing in the export reads it. No pool is sized from either | the PC's | none |
| Processor instruction sets | the processor's own identification | the C runtime; one checksum routine asks and then takes its 256-bit path whatever the answer | the PC's | none on the card; not measured on the processor |
| Priority boost | not asked: set at start | turns the whole process's wake-up boost off (the console has none). Ours are covered too | the call goes to Windows as made | giving the boost back (`VICTORY_TITLE_BOOST`) was measured worse: p50 +0.21 +- 0.08, mean +0.28 +- 0.09 ms (3/12) |
| D3D12 features | the layer answers five queries | nowhere in the export is there a call of that method's shape (four arguments, constant query number and size), in the device init or elsewhere; a call with computed arguments would not show. None of 76 recent log files has our "not implemented" line | console values | none |
| Memory sizes | working set statistics, system memory status, video memory | working set: only a device-lost path and one that traps without development memory; system memory: the crash reporter; video memory: not asked, pools are sized by console type | process commit against the console's limit | none: not asked in the 35 recent logs that hold the layer's notes |
| Display | mode list, HDR query, system SDK version | 60 or 120 Hz makes the frame interval; SDK version gates the large UI | 60/120, SDR | none; the frame rate setting is already patched to 60 |
| GPU time | timestamp queries, and four stamps a frame at the bottom of the pipe | the queries go to the title's timing callbacks; who reads the values was not traced | the clock when the value is written: a start and its end are written together, so the card reads as doing nothing | none found (see below) |
| Occlusion | queries | probes of flares and gameplay checks only (claude/occlusion) | always seen | about 0 (that branch) |
| Storage speed, drive type | not asked | free disk space for saves | the PC's | none |
| Clocks | performance counter | time steps | 10 MHz on both | none |
| Libraries | upscaler query, movie decoder platform info, analytics family and model, locale | upscaler choice, movies, telemetry | DLSS stands in | none |

## The console type: the other branch is not a cheaper way to the same picture

From the call sites of the 64 functions (read in the export; several were seen only at the call, their use not traced):

- Most are capacities and budgets: record and pool counts, streaming budgets, buffer sizes, the audio bank. Memory, not frame time.
- Some are sizes, scales and distances: texture clamps, a render scale, a view distance factor, a halved target. They lower the picture.
- Some choose data by platform name, or only keep the flag. All nine readers of the number 1 or 2 were read: data files, settings
  entries, a content filter by platform, a marker value, and one test of a render target for 4K size.
- None that was read chooses another algorithm, queue, tile size or pass order that would draw the Series X picture for less. The
  whole smaller profile was already "measured and not worth it" ([tried.md](tried.md)).

The one memory item with a plain number: the resident sound bank is 401 MiB on the larger console and 251 MiB on the smaller. Not a
frame item, and whether the smaller sounds differ audibly is not known.

## Threads, on 16 logical processors

Read earlier and not changed by this pass: the title makes job pools of 8, 5, 1 and 1 threads and 5 recording threads from constants;
idle job workers sleep on a semaphore with no spin; named parallel tasks are cut in a constant 8 slices; recording threads are pinned
to logical processors 8 to 12 and two timer threads to 8 to 13. The fence wait is parked by the layer, and `mwaitx` runs on this
processor. The one reader-writer lock with a spin count takes it from its own field (5 callers, not counted live).

The answers to these have been tried, all flat or worse (older runs, numbers from the index of measured things): title threads on all
processors -0.34 / +0.18 ms, recording threads wide +1.17 / 0 / -0.08, a core set apart +2.5 ms at p95, the title's threads raised
+0.11, 8 recording threads (in a group) 30.8 against 31.5 ms. The placement ones were measured with the card as the wall
([findings.md](findings.md), "The title's frame path at the floor and under load"): they say nothing of a frame held by the
processor, and were left open for that case. **Not tried: lowering the title's own `highest` and `time critical`
priorities.** Raising ours to meet them was measured worse at p95 (+2.8 ms, `HELPERS_HIGH`); no number of ours predicts a gain from
lowering theirs, so it is not built.

## Two answers that are not the truth, with no frame cost found

**Card time reads as nothing.** `queue.rs` says it itself: every pair of the four stamps is written when the frame's last
submissions land. A switch gives them a length (`VICTORY_GPU_LOAD_MS`, off); no log or note here shows it ever run in the game.
It is not turned on: a budget fed by card time would take work away as the time grows, which would be a change of picture against
today's (inferred; no such budget has been found). The reader of the values is the thing to find first.

**The frame rate.** The title is told 60 frames a second while it makes some 30 to 40. Its one function that scales a per-frame
item count by that rate then halves it (factor 1.0 below 60, 0.7 at 40, 0.5 from 60): a queue drains in fewer items a frame. No frame time hangs on it.

## Not settled

- A feature query with computed arguments would not show in the search. A live run's log names any query we do not implement; the
  five we do answer are silent.
- Card time: who reads the values, after the callbacks and from the four stamps.
- A few console-type call sites whose use is not visible at the call (listed in the private index).
- What holds the card in the 5 % longest frames is not an answer to a machine question as far as this list goes; it stays open.
