# The card's waits for the processor side, gap by gap (24 December 2026, branch claude/feed-card)

No game run, nothing built. Read from the whole record of the run `set1224-1224-1110` (camera turning, player's settings,
rays; every submission stamped, `VICTORY_FLIGHT_CARD_EVERY=1`, names on): its measured window of 15 s, 564 frames between
presents, p50 26.27, p95 35.30 ms. Scripts outside Git (`lab\feed-card`). Tags: [seen] in the record, [code] read in the
tree, [inf] inferred.

**Answer: no large cut here.** Between one stamped submission and the next send the card stood at least 0.61 ms a frame
(gaps over 100 us; 0.616 with all of them), 4.9 ms in the slowest 5 % of frames [seen]. With every such gap taken out of
the frame it fell in, the record gives p50 25.97 and p95 34.31 (**-0.30 and -0.99**) [inf].

**These are not ceilings** [code]. The record has no start stamp: a submission starts, for it, at the later of the send's
return and the end of the one before (`flight.rs`, `card`). Whatever the card waits for after a send counts as work:
among others the queue's waits for fences the processor signals, the heaps' records (`host/submit.rs`, on in this run)
and a slot's writing (`host/behind_card.rs`). So 0.61 is a floor of the idle between submissions (less some of the 0.04
that falls during the send call itself), and the 26.05 ms a frame under stamped stretches is not the card's busy time.

**What a start stamp sees** [seen]: the run `card2-1116`, the same day, camera turning and rays (`VICTORY_CARD_PASSES`,
28 whole frames, stamps costing 2.3 of its 30.0 ms of card; `lab\feed-card\holes2.py`, the frames of `read_passes.py`).
Between lists it has 3.00 ms a frame of holes:

| holes, ms a frame | between submissions | inside a submission |
|---|---:|---:|
| all | 1.71 | 1.29 |
| 20 us and more | 1.23 | 0.31 |
| over 100 us | 0.96 | 0.01 |

So the idle between submissions is under 2 ms a frame on the mean there (median of its frames 0.99, the most 10.0; its
three longest frames have 2.0, 0.9 and 1.2). That is larger than the record's 0.61 and still no large part of the 18.7 ms
between today's p95 and the goal [inf]. What it is worth at p50 and p95 is not measured: 28 frames with their own stamps.
Which wait each of those holes is, is not measured either.

## What each gap waited for

A gap is the time between the end of one stamped submission and the start of the next. Every 10 us of it was given to what
held the next send then: the line inside a job (its innermost span), the send thread, a list the line's next job waited for
(the translation that ended just before the job began), or no submission by the title yet. The last two are matched by
time, not by an id [inf].

| ms a frame | all frames | slowest 5 % (29) |
|---|---:|---:|
| the line preparing its group | 0.38 | 2.61 |
| the title had not submitted | 0.08 | 1.27 |
| a list not translated | 0.08 | 0.72 |
| the send thread | 0.04 | 0.20 |
| other | 0.02 | 0.08 |
| all | 0.61 | 4.88 |

- **The line, not the list threads.** In the long frames with a gap the list threads were translating, but mostly later
  lists: the next send waited for the line's own job. Of the 20 longest frames, 11 have 3 ms of gap or more; the line is
  the largest part in 9 (one of them a tie), the title in 1. Four of the 20 have no gap at all [seen].
- Inside the line's job, slow frames: the wait for its helpers ("work spread over threads") 0.85, asking the write watch
  0.43, the lists' steps 0.19, copy refreshes 0.17, no inner span 0.16, the pieces' send 0.16, the mips' send 0.11.
- What is sent after a gap is our compare and copy list in 0.56 of the 0.61 ms: the first send of a job [seen].

## The frame ends without each cause

The gap's time taken off the frame it fell in. Neither a ceiling nor a floor of the gain: it takes the processor chain as
free (too much), and it sees only the idle before a send (too little, above).

| taken out | p50 | p95 |
|---|---:|---:|
| nothing | 26.27 | 35.30 |
| every gap | 25.97 | 34.31 |
| the line's job | 26.10 | 34.66 |
| only from the job's start to its first send (what sending a first part early could reach) | 26.18 | 34.93 |
| lists not translated | 26.21 | 34.94 |
| the title not submitting | 26.23 | 34.87 |
| the send thread | 26.23 | 35.08 |

The p95 depends on which frame a gap is charged to (`place.py`): every gap charged two or one frames before or after
where it fell gives 34.87 to 35.16, so the placement above is the kindest of the five. An earlier figure of -1.23 at p95
over frames cut at the card's own submissions (`cardframes.py`) is **not valid**: those are not one a present (702 for
565 presents, none in 23 frames), so it cuts frames short.

## Verdicts

The p95 column is from what the record sees, so each may be worth more or less than it says.

| change | the record, p95 | verdict |
|---|---:|---|
| send a job's first part before the whole group is prepared | -0.37 (half of it: -0.23) | not built for now: the likely gain is small, not proven under the noise; each extra group asks the write watch and lands on its own [code] |
| stop joining while the card is idle at the job's start | -0.08 | not built |
| submitted lists first | | already on (`VICTORY_THIN_SUBMITTED_FIRST=1` in the run) |
| the close and the views pass | | holds list threads, not the card's next send; in no gap on its own [seen] |

## What the record shows besides

- **One of the 3 intervals over 50 ms is a stall of a title thread inside our code** [seen]: the 57.5 ms frame. A title
  thread was 30.4 ms in `CreateCommittedResource` for a ray tracing buffer (`rt/pool.rs`), and our late-wait thread was
  22.6 ms of the same time letting go of what one host list held (`host/lists.rs`, "reset: what the list held, let go").
  No other such call in the window is over 4.6 ms. What held both is in no record. Not fixed.
- **Long spans of ours spend much of their time off a processor** (spans of 5 ms or more) [seen]: the line's jobs 40 %
  of it, list translations 64 %, closes 86 to 94 %. Why is not read here: it is a different question from the card's gaps.
- The 2 to 3 ms of "holes between lists" of the card-passes frames and of
  [live-gap](findings-live-gap-2026-12-22.md) are both kinds (the table above, on `card2-1116`): of the 3.00, 1.71 stand
  between submissions, and of the holes of 20 us and more, 1.23 of 1.54.
