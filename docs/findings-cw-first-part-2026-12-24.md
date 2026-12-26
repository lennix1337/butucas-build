# A job's front goes to a card about to run dry (24 December 2026, claude/cw-first-part; built, not run in the game)

Question: with the two card cuts on, the processor side is as long as the card ([page](findings-live-cuts-2026-12-24.md)),
and the card waits between sends. Can the line give it work sooner?

**State: built, on by default (`VICTORY_SEND_FIRST_PART`, `0`: a job is prepared and sent whole, as before). The gain is not
measured: it takes the game.**

## Where the card waits (records of the six runs; off / on)

- The card stands before a line job's first send, counted from the job's start, 0.22 and 0.44 ms a frame with the cuts off
  (1446, 1450), 0.80 and 0.56 with them on (1452, 1454).
- All of it but 0.001 to 0.004 ms is in jobs of **joined** submissions, by the record's job spans ("the line: submissions
  joined", 6.1 a frame; "the line: a submission", 0.08). The card's stamp "submission" is one per host send, not one per
  title submission: nothing about the number of title submissions in a job can be read from it.

## The rule

In `admit_submission`, under the submission lock, after `group_reads` and before anything of the submission is done: if the
job is sent ahead, is a joined one, and at most one flight of ours is unfinished, it is cut in front of the part that begins
nearest the middle of its host lists. No cut where no part begins inside it, a list stands on both sides or `joinable`
refuses the rest. **Once a job**: after that cut the rest would find the card at most one flight behind almost by
construction (its own front), so it would go a part at a time, each with an asking and a flight of its own, and undo the
joining (`VICTORY_JOIN_PARTS`) exactly when the line is what the frame waits for. A cut of `VICTORY_JOIN_READS` does not use
it up: the piece it leaves in front, or else its rest, may take it.

## What it rests on, read in the code

- **The card gets the same calls.** Each part of a joined job goes in an `ExecuteCommandLists` of its own, cut or not, and
  the cut is only ever where a part begins.
- **The halves are what two submissions are.** Each asks the write watch at its own preparation, is a flight with its own
  writes, and is landed and told in order. Fence signals of a joined job still come after both.
- **`joinable` does not prove that the rest never waits.** It lets through fills that read what the front writes (with
  `VICTORY_JOIN_READS` the card does them behind the flight), and it does not look at texture read-backs, copies at their
  place or bytes the title wrote under the front's declared writes. In a whole job every part's title bytes are brought up
  before any declared write; after a cut the rest's are brought up behind the front's, and where the merge cannot do it the
  line waits for the front to land. Correct, but a cost: not measured. Between the separate sends of today's log such waits
  are 0.0 a frame. **Left as it is**: doing the rest's refreshes in the front would put them back into the part whose time the
  cut is there to shorten (refreshes ahead of writes: 3.1 ms a frame of the line in 1452, the largest stage).

## Cost, per cut

One more asking of the write watch (p50 0.29 ms in 1452) and one more pass of gather and steps on the line, one more flight
to send and to land. How many cuts a frame is not measured; the log line says it.

## What is expected (replay of 1452 and 1454, not measured)

A model with one cut a job at its first preparation, the front holding half of the preparation and of its card time, and
0.3 or 0.6 ms for the second preparation. It sees 2.9 of the 6.1 jobs a frame (those whose card stamps fall inside them) and does not count joinable's refusals.
Two readings of "about to run dry" (card idle at the job's start; under 1.5 ms of work left):

| cut in front of | mean ms | p95 ms |
|---|---|---|
| the middle part (built) | +0.07 to -0.13 | -0.08 to -0.37 |
| the second part (first build) | +0.45 to -0.08 | +0.34 to -0.16 |

The line's time grows by 0.1 to 1.4 ms a frame (cuts times the second preparation). The mean is under the noise of a run.
An earlier model that gave p95 -0.6 to -1.1 had a cut point that was not the built one; those numbers do not hold.

## The confirmation run

- Same executable, default and `VICTORY_SEND_FIRST_PART=0`. **Without a lower p95 the change comes out.**
- Log: `jobs cut so that their front goes to a card about to run dry, per frame`: cuts, refused by joinable, by why.
- Log: `title memory changed under shader writes` and `title memory read` (settles) still 0.0 a frame, read beside the cuts.
- Record: the card's gap inside a job before its first send down; the line thread's job time, and the relay's landing time
  (one flight more a cut), not up by more than the gain.
