# Why the long frames have more on our line (23 December 2026, branch claude/long-line)

The question, from [the beat page](findings-beat-2026-12-23.md): the long frames have more work on the submitting thread, and a
ms of it lengthens its frame nearly one for one. Why those frames? Read from the flight records that exist and the code, and
one bench of constructed memory. No game run. Scripts, the bench and its output outside Git (`lab\long-line`). Tags: [seen]
in a record or log, [code] read in the tree, [bench] timed here (9800X3D, `quick` profile), [inf] inferred.

**Answer. Open for play.** Most of the records the question came from are of the world's appearance, not of play. In the only
two unperturbed records with the camera turning (19/12, an older build), a long frame is mostly the line with nothing to do
(9.9 of 14.8 ms more); of the 4.9 ms more of line work, 2.9 are the submission lock held by a list thread that waits for
landings (mended on 22/12) and the rest goes with more submissions and more copy refreshes. Which copies, and whether their
bytes are more, is in no record. No record of the current build with the camera turning exists. Built: what a next record
needs to say it.

## Which records say what

| Records | Frames | What they are |
|---|---:|---|
| 17 of the beat page's 22 (19/12) | | the world's appearance: they begin 33 to 43 s after the recorder [seen] |
| the record of 23/12 | 140 | the world's first 4.3 s, camera still: first world second 14:16:22, record written 14:16:26, camera trigger 14:16:29.7 [seen] |
| `lp-new2` freeze-4 and severe-drop-5 (19/12) | 255 | camera turning, no switch under test [inf: this run's log has no recorder line, so its start is placed by the other runs'] |
| `BURN_SUBMIT`-4, `BURN_LIST`-4 (19/12) | 99 | camera turning, time added on purpose in some frames (`VICTORY_BURN_*`) |
| recording runs, after the entry (19/12) | | camera still and the recorder of submissions on: not used |

200 of the 228 pairs of a long and a short frame on the beat page come from the 18 records of the entry [seen]. Its figures for
the long frames (25.8 against 13.9 ms of line work, 6.2 against 3.4 of asking, 4.9 against 1.7 spread over threads, 5.3
against 1.9 under writes) are therefore mostly of loading.

## With the camera turning

`lp-new2`, 255 frames, p50 28.2, p95 46.0 [seen]. A frame of each kind, mean:

| A frame | over 38 ms (35) | 27 to 34 (86) |
|---|---:|---:|
| interval | 44.8 | 30.0 |
| line in no span | 25.7 | 15.8 |
| of that, no list thread translating either | 6.5 | 1.2 |
| line work | 19.0 | 14.1 |
| the submission lock | 2.94 | 0.00 |
| refresh stages | 4.99 | 3.87 |
| asking the write watch | 3.66 | 3.05 |
| the line's present | 2.42 | 1.68 |
| askings / refresh stages, number | 8.8 / 8.4 | 7.8 / 7.7 |
| the line's own copy refreshes of 5 us or more | 22.5 | 17.6 |
| of 100 us or more | 2.8 | 2.0 |
| ms an asking / a refresh | 0.42 / 0.078 | 0.39 / 0.079 |

- **The lock:** at every wait of 2 ms or more a list thread is in a wait for landings that began at or before it [seen].
  That is the fault of [line spikes](findings-line-spikes-2026-12-22.md), mended by `VICTORY_SETTLE_UNLOCKED` and
  `VICTORY_SYNC_FLOWN` after these records. The record of 23/12 has no such wait, but it is of the entry.
- **The rest of the line's extra time is more of it, not slower:** 13 % more askings and 28 % more refreshes of the line's own,
  each about as long as in a normal frame. `BURN_*` agree: refreshes 21.2 against 16.5, the refresh stages 4.74 against 3.41 ms.
  The count is of the line's own refreshes of 5 us or more: these records have nothing of the pools' helpers.
- **Not a pile-up behind a long frame** as far as this goes: the frame before a long one is 26.8 ms on average (all: 29.5)
  [seen]. A stand inside an earlier frame is not excluded.
- **Not the causes of the entry:** standing behind the relay is 0.08 ms of a long frame here.

p95 with a cause out. The lock's figure is the same with the next frame taking back nothing or 0.46 of it; the ceilings are
with nothing taken back:

| Taken out | p95 gain | State |
|---|---:|---|
| the submission lock's waits (35 frames over 38 become 30) | 1.7 | mended 22/12, not seen in a turning record |
| then, at most: refresh stages never over their mean of the normal frames | 1.7 | **open: which copies** |
| then, at most: askings the same | 0.5 | below the bar alone |
| then, at most: refresh stages, askings and the present together | 2.3 | a ceiling, not a cut |

The mips' drain and the helpers' jobs cannot be priced here: these records have no span of either. 255 frames make p95 the
13th longest: the sizes are rough.

## The world's appearance (the record of 23/12)

This is loading, not the p95 of the camera turning. A first leave of a piece is expected here: a copy is left on the card
after 8 landings.

ms of the line in each frame over 38 [seen]. "Behind the relay" is what the asking and the stale pass took over their usual
0.25 and 0.4 ms while the relay was 2 ms or more in its gathering before a fetch; it is part of those two.

| Frame | ms | next | refreshes | asking | under writes | of those two, behind the relay | mips' drain | 256 lists in the air |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 0 | 41.2 | 46.5 | 4.2 | 3.1 | 0.9 | 0.0 | 6.3 | 9.6 |
| 1 | 46.5 | 68.3 | 3.7 | 12.1 | 1.5 | 10.2 | 2.5 | 0.0 |
| 2 | 68.3 | 27.2 | 7.1 | 4.3 | 1.4 | 0.0 | 3.4 | 0.0 |
| 4 | 50.2 | 37.0 | 6.2 | 3.2 | 1.9 | 0.2 | 1.8 | 0.0 |
| 8 | 42.7 | 36.0 | 6.7 | 10.4 | 3.5 | 6.8 | 4.6 | 0.0 |
| 11 | 44.2 | 40.7 | 8.6 | 4.9 | 0.8 | 1.5 | 2.7 | 0.0 |
| 12 | 40.7 | 28.3 | 2.9 | 2.6 | 0.7 | 0.0 | 4.7 | 0.0 |
| 16 | 41.8 | 35.3 | 5.1 | 3.0 | 0.5 | 0.0 | 0.3 | 0.0 |
| 18 | 39.4 | 45.3 | 3.5 | 9.4 | 1.6 | 7.2 | 2.3 | 0.0 |
| 19 | 45.3 | 39.6 | 3.4 | 9.6 | 1.3 | 7.0 | 0.4 | 0.0 |
| 20 | 39.6 | 40.6 | 3.0 | 6.1 | 1.5 | 4.0 | 0.9 | 0.0 |
| 21 | 40.6 | 34.1 | 5.9 | 3.3 | 0.7 | 0.0 | 0.4 | 0.0 |
| 37 | 54.7 | 13.1 | 1.8 | 7.2 | 27.7 | 30.4 | 1.2 | 0.0 |
| 72 | 38.6 | 25.8 | 3.7 | 2.4 | 3.8 | 0.0 | 0.0 | 0.0 |
| 88 | 48.1 | 29.9 | 4.0 | 2.2 | 0.8 | 0.0 | 0.1 | 4.4 |
| 91 | 40.2 | 21.2 | 6.0 | 2.3 | 0.5 | 0.0 | 0.1 | 0.0 |
| 120 | 39.8 | 28.3 | 5.5 | 2.5 | 5.5 | 2.1 | 0.0 | 0.0 |
| 123 | 42.8 | 10.7 | 4.6 | 6.8 | 7.8 | 7.4 | 0.1 | 0.0 |
| 132 | 39.1 | 20.8 | 2.8 | 2.3 | 1.5 | 0.0 | 0.0 | 2.9 |
| 27 to 34 (50, mean) | | | 3.5 | 2.8 | 2.3 | 0.1 | 0.3 | 1.1 |

- **Standing behind the relay explains part of 7 of the 19 long frames** (4 ms or more of it: frames 1, 8, 18, 19, 20, 37,
  123), 4.0 ms of a long frame's 20.0 of line work on average. With all of it out, 12 frames are still over 38 ms.
- The relay's gathering before a fetch ran 5 to 32 ms in 19 landings, most of it on a processor, and in 13 of them the fetch
  and the merge after it took under 1 ms: the pieces were left, not fetched [seen].
- Askings of 5 to 8 ms in the same moments had 0.2 to 0.5 ms on a processor and waited at a push lock, the kernel's lock on
  the address space [seen]. Frame 37's stale pass waited 25.8 ms at a lock while the relay gathered for 32 [seen]; that it is
  one of the copy's locks that `lazy::defer` holds over the whole copy is [code, inf].
- **The gathering's time may be cut since** by [tail-small](findings-tail-small-2026-12-23.md) (a region query for each
  piece), built after the run [inf: the long gatherings have no span inside, and that page did not measure the rest of the
  time]. That page did not time the views' path, which the title's big heaps take. Timed now [bench], constructed sections of
  128 MiB, three runs, `VICTORY_LAZY_REGIONS=0` and without, the same executable:

| First leave, us a piece | before | after |
|---|---:|---:|
| private memory, 40 pieces a call (the first call of the process) | 1,468 to 1,637 | 42 to 54 |
| private memory, 400 pieces | 164 to 196 | 11 to 14 |
| two views, 40 / 400 | 354 to 469 / 221 to 267 | 44 to 93 / 20 to 23 |
| five views, 40 / 400 | 316 to 451 / 239 to 261 | 42 to 90 / 20 to 28 |

p95 of this record with a cause out, the next frame taking back 0 / 0.04 / 0.24 / 0.46 of it (p95 44.2, the 7th longest
frame):

| Taken out | with the standing in | with the standing out |
|---|---|---|
| standing behind the relay | 3.4 / 3.4 / 2.9 / 2.5 | |
| the mips' drain (textures and, at times, a block of texture memory made on the line) | 1.5 at all four | 0.8 |
| the largest job of a refresh stage over 1 ms shared by four | 3.4 | 1.6 |

The mips' drain is over 1 ms of p95 while the standing is there and under it once it is gone, and whether it is gone is not
measured. The helpers' figure overlaps the standing (with it in, the largest jobs include it) and is a ceiling: what a job
is made of has no span. A helper that starts late is not it: the largest job begins 0.18 ms after its stage at p50 and 1.5
at p99.

## Candidates

| Candidate | Verdict | Why |
|---|---|---|
| the submission lock under a list thread's wait | done since (22/12) | in the turning records of 19/12, 1.7 ms of p95 |
| fewer or cheaper copy refreshes in long frames | **measure first** | the one cause open in play with 1 ms or more in its ceiling (1.7); which copies is not recorded |
| the queries of a first leave | done since (tail-small) | the entry only |
| the mips' drain off the line | not built | entry only, one record, 0.8 to 1.5 ms of its p95 |
| sharing one copy's refresh | not built | no gain can be predicted: the job's parts have no span |
| the stale pass over more threads | not built | one job a copy, one copy holds nearly all |
| 256 lists in the air | not built | 0.1 ms, the landing's own time |

## What a run must record

A record **taken while the camera turns**, of this set: the whole record of
[fault names](findings-fault-names-2026-12-23.md) (`VICTORY_FLIGHT_NAMES=1`, with `VICTORY_JOB_TIMES=1`), so that no long
frame is without one. Entry and turning seconds are read apart.

1. `a copy's refresh: copy << 32 | bytes`: in the long frames against the normal ones, more copies, one copy more than once
   in a frame, or more bytes. Threads apart: the line's and the helpers'.
2. `waiting for a copy's CPU side`, `waiting for a copy's list to go up`, `waiting for a copy's left pieces`, and the
   submission lock, on the submitting thread and its helpers. A wait beside `landing: pieces left for the first time` is
   behind first leaves; if those price at 1 ms of p95, `lazy::defer` is to let the copy's locks go between pieces.
3. `lazy: region queries` against `lazy: pieces asked about`, and `lazy: us in region queries`: the cut of tail-small is in
   the game if a call makes a few queries (one a region and view) whatever the pieces, and their time is a small part of the
   span. The held time over the pieces tried does not say it.
4. `gather: mips send` in the turning seconds.
5. The line in no span: what the title's jobs and its own threads did in the 6.5 ms where no list was being translated.
6. A helper's refresh job of 2 ms or more: what it stood at.

## What was built

The flight record only, no switch, nothing the layer does changes:

- `lazy.rs`: `landing: pieces left for the first time` (the copy's locks held by `defer`; written when a piece was tried or a
  region asked, and like every span only if it lasted the record's least, some us) with the three numbers above.
- A span where the submitting thread and its helpers wait for a lock that `defer` holds: the CPU side (the stale pass, the
  refresh under a flight), the list to go up (noting what a refresh changed, taking what goes up), the left pieces
  (`held_in`). Others hold the first two too (a landing's merge): the span names the lock, what ran beside it the holder.
  `lazy::cut` needs none: its caller has the list to go up, which `defer` holds around the pieces.
- `host/refresh.rs`: the copy's number and the bytes of each refresh of 5 us or more.

Seen in constructed calls [bench]: the values (1, 2 and 5 queries a call with the cut for one, two and five views; 40 to
2,000 without), the span, and the wait at the left pieces. Not seen in a record of the game; what the added events cost the
recorder's rings was not measured (one more event a kept refresh).
