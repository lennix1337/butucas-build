# What starts a long frame (24 December 2026, claude/long-frames)

**No one event starts it. Two causes of ours end at a line of code and are mended. Both together are small: about 0.23 ms
of p95 by replay, a ceiling. Which of the two carries it is not settled (second reading below). Not compiled, not run.** The
larger shares (list translation not done, copy refreshes, the write watch) have no mend at hand.

Read from the records of 13 openings of 24/12 (camera turning, player's settings: 1446, 1450, 1456, 1519, 1521, 1527,
1529, 1642, 1806, 1807, 1809, 1826, 1833): 7,236 frames between the line's presents, p50 26.71, p95 36.13 ms (means over
the openings). No game run, no build, no replay. Three readings were made apart (a walk back along the processor chain,
events against chance, the code); this page merges them. Scripts outside Git (`lab\long-frames`, the merge in `merge`).

## What the processor side was at while the card stood

The longest 5 % of each opening (368 frames, 39.84 ms, card standing 5.93 ms) against the middle half (26.72 ms, standing
0.60). Each moment of standing is in one row, so the shares add up.

| the processor side, while the card stood | ms a long frame | share | in a middle frame | p95 with the excess over the middle gone |
|---|---:|---:|---:|---:|
| the line waits for list translation | 1.72 | 29 % | 0.12 | 35.34 |
| the line's copy refreshes | 1.27 | 21 % | 0.13 | 35.61 |
| asking the write watch | 0.60 | 10 % | 0.09 | 35.80 |
| the title had not submitted | 0.58 | 10 % | 0.08 | 35.89 |
| other work of the line's job | 0.57 | 10 % | 0.06 | 35.78 |
| sends of pieces and mips | 0.49 | 8 % | 0.04 | 35.90 |
| the send thread | 0.26 | 4 % | 0.05 | 35.93 |
| the lists' steps | 0.25 | 4 % | 0.03 | 36.00 |
| copy locks of 2 ms or more | 0.08 | 1 % | 0.00 | 36.13 |
| gathering what to ask about | 0.06 | 1 % | 0.01 | 36.09 |
| during a sweep, three list threads or more standing | 0.04 | 1 % | 0.00 | 36.12 |
| a bake's wait for landings | 0.01 | 0 % | 0.00 | 36.13 |

- **All the standing gone: p95 33.88 (-2.25), p50 25.96.** That is the most any processor mend can give these frames. The
  card's work is still there.
- The replay takes from each interval the standing of the card frame that ends after its present (in run 1446 its
  correlation with the interval is 0.44, the card frames around it 0.21 or less), all of it passed on: the title waits for
  the card of the frame before, so a card that ends sooner wakes the title sooner. A ceiling.
- "Waits for translation" and "not submitted" are told apart by whether the title had submitted since the line's last job
  began (inferred).
- The waits a sweep or a bake cause show mostly after them, under translation: the next table is for events.

## Events, each against the same event moved in time

"Moved": the same events shifted by 0.4 to 2 s inside the window, eight shifts. "Gain": p95 with the standing over the
median taken out of the frames the event touches, real against moved.

| event | a second | a long frame at it or next, real / moved | standing over the median in 3 frames, ms, real / moved | p95 gain, ms |
|---|---:|---|---|---:|
| sweep of idle textures, 3 ms or more | 0.96 | 26 % / 15 % | 4.83 / 3.63 | 0.14 |
| the same, 8 ms or more | 0.29 | 36 % / 17 % | 6.93 / 4.35 | 0.09 |
| refresh stage, 4 ms or more | 0.75 | 32 % / 13 % | 4.59 / 3.62 | 0.14 |
| gathering, 3 ms or more | 0.49 | 40 % / 14 % | 5.86 / 3.73 | 0.10 |
| copy locks, 2 ms or more | 0.96 | 30 % / 15 % | 4.86 / 3.77 | 0.09 |
| pieces send, 2 ms or more | 0.53 | 33 % / 14 % | 5.74 / 3.69 | 0.07 |
| mips send, 2 ms or more | 0.30 | 32 % / 11 % | 4.44 / 3.45 | 0.06 |
| a bake's wait, all upload lists in the air | 0.21 | 25 % / 13 % | 6.60 / 3.63 | 0.02 |

Each event comes with long frames more often than by chance, and on these openings each moves p95 by 0.14 ms at most (on
13 others a bake's wait moves it 0.18: below). For the sweep the real
replay (35.88) is only just under the least of the eight moved ones (35.90 to 36.08); the bake's (36.09) is inside them
(36.08 to 36.13). The refresh stage's (35.91, moved 36.03 to 36.10) is the clearest, and its cause is not traced. The
sweep's figure is of the whole sweep; the part of it that is the look at the slots is not split off. The two mended events
together: 0.23 (35.77 against 36.00 moved, the least moved 35.85), a ceiling.

## Second reading, on 13 openings the page did not use

Own parser and replay (`lab\long-frames\second`), on 1110, 1531, 1534, 1824, 1828, 1830, 1832 and the six of the `all` set
at 1523, 1525, 1532, 1657, 1804, 1811 (7,231 frames). On the page's 13 it gives the page's p95, standing, ceiling and sweep,
bake and both gains to the hundredth. Not looked at: 1648, 1652, 1701 (p95 47 to 59 ms) and the cuts set.

| | the page's 13 | 13 others |
|---|---:|---:|
| p95, ms | 36.13 | 36.83 |
| card standing, long / middle frames, ms | 5.93 / 0.60 | 6.23 / 0.66 |
| p95 with all standing gone | 33.88 | 33.94 |
| share: list translation / title not submitted / write watch, % (own cut) | 31 / 8 / 10 | 29 / 8 / 10 |
| gain, sweep of 3 ms or more, ms | 0.14 | **0.04** (inside its control) |
| gain, a bake's wait | 0.02 | **0.18** (outside its control) |
| gain, both | 0.23 | 0.24 |
| gain, refresh stage of 4 ms or more | 0.14 | 0.15 |
| correlation of an interval with the card frame after it / the next best | 0.47 / 0.23 | 0.47 / 0.20 |

- **All 26 pooled:** sweep 0.09 (36.30 against 36.33 to 36.43 moved), bake 0.10 (36.35 against 36.42 to 36.47), both 0.23
  (36.12 against 36.27 to 36.39). Of the two mended events only the sum holds on either half.
- **The replay does not show the sweep mend's own gain.** Sweeps with three list threads or more standing through them
  move p95 by 0.02 (inside the control), the others by 0.05: what makes a sweep's frame long is not shown to be the stall
  the mend removes. Between 0 and about 0.1 ms.
- **The event comes before the lateness.** Share of long frames, the frame before the event's / the event's own (chance 5):
  sweep 5 / 18 %, bake wait 3 / 37 %, refresh stage 2 / 24 %. Most come without one: 82 % of the sweeps and 63 % of the
  bake waits start in a frame that is not long.
- **The sweep's lock holds up.** Sampler looks at list threads at the slots' lock: 17 of 22 inside a sweep, 2 of 239 outside.
- **The bake's wait is the full lists:** 44 waits, p50 12.5 ms, mean 11.4 (13 others: 71, 13.4, 12.5). On the 13 others every
  sampler look at a list thread inside such a wait stands under a settle (83 of 83, 71 of them called from `bind_inner`), and these logs
  count no `bake.settled` and no refused table, the other settles of that path but a bake with nothing recorded.
- **What the mends cannot break, read in the code:** a free dynamic slot is in no list's tables, and every give-back drains
  its list, so a marked slot is nobody else's; no log has a line of a table refused or waiting for slots. A bake list shares
  its command allocator with other lists; each extra upload in the air counts among the 256 lists the line lets be in the air
  and holds its upload memory until it lands (neither measured).

## Where the readings differed

- **The sweep.** One reading had it as company only. The sampler settles it (its script run again): of 57 looks at list
  threads standing 8 ms or more inside a sweep, 48 wait at the lock dynamic descriptor slots are taken under; outside, 3 of
  637 (31 openings).
- **The bake's wait: wait for the oldest upload only, or make more lists.** The card's ends of our own submissions bunch at
  the end of the wait: waiting for the eighth from last alone would have taken 10.5 ms on the mean against 11.4 (that those
  submissions are the bake uploads is inferred). So the oldest is no sooner; more lists.
- **One cause for most long frames:** none holds. Translation is the largest share and is not an event.

## The two mends

1. **The sweep does not hold the slots' lock while it makes descriptors** (`VICTORY_SWEEP_SLOT_CLAIM`, on; 0 is the old
   form; `descriptor/host/slots.rs`). Its look at free dynamic slots held the lock over each 2,048 slots: for each free one
   that shows something, the slot's lock and a map, and for each let go a null view and a retirement; then it took the lock
   again at once. Now it holds it to copy which of the 2,048 are free, to
   mark the ones it lets go as taken, and to give them back. A marked slot is given to no list, which is what the lock gave.
   What is let go is what was seen twice: looked at again under the slot's own lock. One difference: a list that asks while
   some are marked has that many fewer to find (at most 2,048 of some 500,000); if none, it settles and asks again, as when
   the ring is full.
2. **A bake with no upload list free gets a new one** (`VICTORY_BAKE_LISTS_GROW`, on; 0 is the old form; `draw/bake.rs`).
   With 8 in the air a list thread waited for everything in the line: 44 waits in 195 s, 12.5 ms at p50. The lists are now
   one for each upload in the air, as the struct's comment already said. `bake.lists_past_the_kept` counts the ones made
   past 8. The memory they take is not measured.

**Before they count:** `cargo clippy -p victory-gpu --all-targets`, the descriptor heap tests (the kept-store one drives the
new look), then a run: no sampler look of a list thread at the slots' lock inside a sweep, no `a blocking fence wait` on a
list thread, `bake.lists_past_the_kept` small and private commit as before.

## Open

- **Refresh stages of 4 ms and more** (146, mean 5.49 ms, the line on a processor 7 % of it). In 140 of them one copy's
  refresh on one thread is over half the stage (p50 93 % of it, on a processor 8 %). In 127 of the 146 that job has one
  stretch of 40 % of the stage or more; as 50 of those end, a hold of the guards' lock or of a block's claim begins, so it
  stood there; as the other 77 end, none of 5 us or more does, and what it stood at is not in the record. In 77 of the 146 a title thread
  opening a guarded block (`ring_soft.rs::open_faulted_work`: a write fault, or the ring's openings ahead) holds the
  guards' lock shared for over 40 % of the stage; in 38 it holds a block's claim alone as long. In 34 a fault waits for
  such a claim, and in 15 a thread waiting to have the guards alone (the title freeing memory, `title_memory_freed`) is
  named. A waiting writer stops new shared takers, so the line's refreshes may stand in that queue (inferred). The line's
  and its helpers' own lock waits are not in the record: record them as the faults' are, before anything is changed there.
- The locks of the pieces' and mips' sends: the holder is not recorded.
- The title not having submitted (10 %): what it waits for, and our share in it, not measured.
- What the two mends give in the game: not measured.
