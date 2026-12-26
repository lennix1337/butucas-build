# CPU: the line, its wide pool and the send thread (22/12, claude/cpu-line)

The one serial stage of the frame: `victory-submit`, `victory-wide`, `victory-send`, about 31
thread ms of a 32.6 ms frame. Records and logs of 19 and 20/12, one bench and three probes of
22/12 on a PC shared with other builds (spread of one run to the next about 25 %). No game run.

## Where it goes

Threads, ms a frame (19/12, release with in-run A/B): submit 9 to 15, wide 10 to 11, send 4.5
to 5.4, under 1 to 2.

The line's own time by part, five flight records of 20/12 (1,350 frames, frames ranked by the
line's work), ms a frame:

| part | frames p40 to p60 | frames p90 to p95 |
|---|---|---|
| all of the line's work | 8.67 | 15.34 (slowest 5 %: 23.55) |
| asking the write watch | 2.30 | 4.50 |
| work spread over the kept threads | 1.78 | 3.71 |
| stale pass spread | 0.96 | 5.16 |
| gathering what to ask about | 0.45 | 3.82 |
| lock waits | 0.08 | 0.77 |
| page faults | 0 | 0.85 |

Why p95 is twice p50: every part grows together (40 % more joined submissions in those frames),
and three that are near nothing at the median come in: the stale pass, the gathering and lock
waits. The gathering's time has no spans under it; it overlaps texture streaming (heap sync,
DirectStorage). Which of its calls stalls is not known: `VICTORY_SUBMIT_GATHER_FLIGHT=1` names
them and no record was taken with it.

Counts of a frame (19/12 diagnostics): 9.4 jobs sent, 3,429 copies refreshed in 8.6 front
flushes, 13,534 refresh steps, 582 declared writes, 162 fills, 17.7 to 19.5 fork-joins (the
caller worked 5.1 to 6.0 ms and waited 2.0 to 2.3), 6.1 ms in sends.

## What the console did

Asking, refreshing and the stale pass exist because our copy of title memory is another memory
than the one the card reads. The console has neither. Its queue waits for a memory word itself.

## Measured here

`scripts/lab/linebench.py`: the real `Batch` and `Shadow::update` over write-watched memory,
360 spans a submission, 60 of them written by the title. **`VICTORY_NATIVE_R2` and its layout are
off in the bench** (it has no card heap of the title's); the other switches are the player's. One
run a row.

| switches | all threads, us of processor | line's thread, us | line's wall p95, us |
|---|---|---|---|
| the player's, R2 native off | 512 to 730 | 244 to 330 | 360 to 520 |
| `VICTORY_WIDE_REFRESH=0` | 475 to 610 | 475 to 610 | 580 to 735 |

The line's thread: asking 170 to 235, naming the refreshes 18 to 30, flush 35 to 40.

**This bench says nothing about the wide pool's arms.** Its threads other than the line's are 270
to 400 us a submission, 2.6 to 3.8 ms a frame at 9.6 submissions, and by the `WIDE_REFRESH=0` row
only 0 to 1.25 ms; the game's `victory-wide` is 10.1 to 10.6 ms. One run each of `WIDE_MORE=0`,
`WIDE_ADAPT`, `SIEVE_WIDE`, `WIDE_LAZY_WAKE` and `WIDE_JOIN_ATOMIC` is no verdict on any of them.

## The wide pool: what a fork-join costs beyond its work

`pool_cost_of_a_fork_join` (in `host/line_bench.rs`): the real `wide_each`, each number busy for a
time on the clock (every sixteenth 8 us, the rest 0.3 us), 1,000 calls 1 ms apart, medians of 3
alternating rounds, with no other load and with 12 busy threads (PC shared, 22/12). Processor us a
call, all threads; wall p50 of the caller, the two loads.

| 400 numbers, 349 us of work (measured solo) | load 0 | load 12 | wall p50 |
|---|---|---|---|
| the player's: 8 helpers, wake sleepers | 449 | 442 | 73, 77 |
| `WIDE_MORE=0` (4 helpers) | 387 | 420 | 132, 198 |
| `WIDE_ADAPT=1` | 415 | 448 | 101, 107 |
| `WIDE_CHUNK=1` | 415 | 449 | 67, 79 |
| `WIDE_SPIN=50` | 802 | 752 | 59, 84 |

| 100 numbers, 109 us of work (135 under load) | load 0 | load 12 | wall p50 |
|---|---|---|---|
| the player's | 179 | 216 | 38, 50 |
| `WIDE_MORE=0` | 147 | 196 | 63, 80 |
| `WIDE_ADAPT=1` | 140 | 172 | 69, 82 |

So the queue, the wakes and the sleeps are 70 to 100 us a call. At 15 to 19 calls a frame that is
1.0 to 1.9 ms of the pool and its callers; the rest of `victory-wide`'s 10 ms is work (copies,
compares, merges) [inferred: the bench's numbers are on the clock, so it does not show how work
bound by memory changes with the number of threads]. The arms that lower it lengthen the caller's
wall, and `WIDE_ADAPT` and `WIDE_LAZY_WAKE` were already worse live (findings.md). No arm takes
2 ms: nothing changed.

Which caller the work belongs to was not split in any record or log. It is now: each job a thread
runs is a span of the flight recorder named by the file that forked it, its argument the line
(`shadow::wide`), so the next dump of a game run says it. About 20 ns a job; a job under 5 us is
counted, not kept.

## ExecuteCommandLists on the send thread

Wall time in the calls, graphics and compute queue, three records of bad periods of 20/12:

| record | ms a frame p50 / p95 | us a call p50 / p90 |
|---|---|---|
| flight-22300-severe-drop-4 | 5.1 / 7.5 | 794 / 1,356 |
| flight-16552-severe-drop-3 | 6.5 / 12.7 | 933 / 1,828 |
| flight-22300-freeze-6 | 5.3 / 9.0 | 503 / 1,233 |

This is wall, not processor time: the whole send thread is 4.5 to 5.4 ms of processor a frame in
another run, with the card copies and the recording done on it. These records carry no processor
time for a span. The line waits for the send thread 0.8 ms a frame (diagnostics, 19/12). What the
driver waits for in the call is not known. The probe below (empty lists, one barrier, one copy)
says nothing about a title list with thousands of draws; only its own verdict (leave out empty
lists) rests on it.

`GetWriteWatch` with reset, us a call, process otherwise idle: 64 KiB 0.5, 1 MiB 0.9, 4 MiB
2.8, 16 MiB 10, 64 MiB 52, 182 MiB 105. About 3 ns a page walked, so only asking less helps
(`findings-said-writes-2026-12-22.md`). With 12 busy threads 2 to 4 times that. The answer
array is probed whole by the kernel; the layer passes one entry a page, so nothing to cut.

`ExecuteCommandLists` (RTX 4070 SUPER): an empty list 0.02 us, a list of one UAV barrier 0.03,
of one small copy 1.1. The recorded frame has 685 lists, 113 empty and 214 of barriers only:
dropping them saves under 0.02 ms of the send thread. Rejected, as on 10/12.

## Built

The line spins (`VICTORY_LINE_SPIN`) only when a head of it waits for a memory value or a
fence. A stand at translations alone sleeps, and the list thread that ends the translation
wakes it (`line_moved`). The wake cannot be lost (`Lane::wake` takes the lane's lock) and the
sleep is timed (1 ms).

**The saving is not measured and may be near zero.** The line sleeps only when no head at all waits
for a fence or a value. In the 19/12 stand lines the time with a head at a translation is about the
sum of the value-oldest and translation-oldest times, so both kinds often stand at once, and those
stands still spin. The bound, if they never did, is 0.5 to 1.1 ms of thread time (of 1.9 to 4.7 ms
of stands), a tenth of that in core time. The stats line now says how many ms a frame were stands
at translations alone: read it from a game run before claiming any figure.

## What the spin takes from the core

A probe: integer work on one logical processor, the line's kind of wait on its sibling, 15
alternating rounds of 60 ms, median of the work done. This CPU has `monitorx`/`mwaitx`.

| the sibling | work left to the other thread | a look every |
|---|---|---|
| asleep | 100 % | |
| pause loop, 20 us (today) | 90.3 % (89.9 to 90.5) | 20.0 us |
| `mwaitx` C0, 20 us timer | 89.0 % (82 to 91) | 20.2 us |
| `mwaitx` C1, 20 us timer | 99.7 % (96 to 100) | 20.2 us |

So the spin costs its sibling a tenth of the time it lasts: 0.14 to 0.28 ms a frame. That is
also all the built change can return in core time, about a tenth of its 0.5 to 1.1 ms of thread
time. `mwaitx` in place of the pause loop is left out: under 0.3 ms, and Windows counts the
wait as thread time all the same.

## The title's side

The submit thread (0x142481e90) takes entries of a 96-slot ring. An entry's records are 80
bytes: lists (gathered and sent by one `ExecuteCommandLists`, up to 256), a frame wait, a
callback, a present. Behind them a semaphore is released, the queue is signalled and the value
is also stored to a memory word by the processor. Its calls reach us about 11 times a frame,
spread over the whole frame, so the line cannot have its work earlier from this thread.

The store is at 0x14248261e, right after `Signal` (0x142482608). The entry says where: +0x30 the
fence, +0x38 the word's address, +0x40 the value. No call of ours announces the store. It is a
**candidate** writer of the values the line stands at (up to 5.3 ms a frame in the diagnostics
lines), not a proven one: the lists' waits (`wait_value`) were not matched against these words.
`announce::value_waited` has the waited addresses in a diagnostics run.

## Which title memory could live where the card reads it

Answered before by the census by class (findings.md, claude/mem-census, and the verdicts after it):
`VICTORY_NATIVE_R2=2` with the wide layout has R2, R3 and the front of R4 on the card; R3 and R4
are written by the card too, and hooks for what is left of them were rejected on paper; the 16 GiB
reservation, the 1.3 GB pool and the page pool are outside the native model (the title reads what
lands). No new census was taken here.

## Next

| what | gain at most | size |
|---|---|---|
| read the wide pool's jobs by caller in the next flight dump | splits about 10 ms | a game run |
| asking: statements for the 16 GiB reservation (writer census first) | 0.86 ms of line | said-writes front |
| name the gathering stall with `VICTORY_SUBMIT_GATHER_FLIGHT=1` | up to 3.4 ms of line at p95 | one record, then the fix |
| `ExecuteCommandLists`: processor time against wall (a dump of 22/12 on has `ran_us` for spans of 5 ms or more) | not known | a game run |
