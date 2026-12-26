# The write faults on the title's descriptor heap (24/12, claude/heap-guard)

Built, on by default, **not run in the game**. From the record of run set1224-1224-1110 (70 to 85 s, 563 frames, camera
turning, player's settings), the code, and constructed inputs.

## What the run said

Write faults on guarded pages: 229 a frame, 22.4 thread ms a frame. On the title's heap of 54 MiB, by region and by the
line that had guarded the block:

| Region | Guarded by | Faults a frame | Thread ms a frame |
|---|---|---:|---:|
| The ring of tables (16 MiB) | the records round (`watch/journal.rs`) | 45.4 | 11.26 |
| The ring of tables | the buffer copy (`shadow/update.rs`) | 16.1 | 3.83 |
| The records in front of it (11 MiB) | the records round | 32.7 | 1.70 |

- The ring is memory the layer hands out itself (`victory-core` `r2gap.rs`): the title's two table allocators are hooked.
  Every block of it had been guarded since the ring's turn before, so every block was a fault for all the recording threads
  at once: one opened it (34 a frame), the others stood (26 a frame, 11.7 ms).
- Most of the standing came **after** the opener had left its fault: ring 10.55 ms of 11.60, all other guarded pages 3.89 of
  4.51. The block was open by then (what the waiters still stood for: below).

## What was built

**The table ring is not trapped** (`VICTORY_TABLE_RING_OPEN=0` turns it off). When the ring comes into a block, the
allocator's hook opens that block and the next before a table in them is written, and neither is guarded while the ring
hands out of the first (`Guards::rests`). Exact whatever the ring says: an open block is told as written at every asking, to
the records round and to the buffer copies alike, and once guarded again a write faults as before. A late write (a table
filled after the ring left its block and it was guarded) is one ordinary fault.

What it costs:

- **Copies.** The block being filled, the one ahead of it and those that still rest after their opening are told as written,
  so each asking compares and copies them again. The two kept open are at most 128 KiB an asking; the volume in the game is
  not measured.
- **The recording threads.** A block opened ahead is a change of protection with no exception, on the thread that allocates.
  The port 6 line tells the openings and their milliseconds; a wait for a claim in there is in no fault's record.

## The standing after the opener left: not the claim taken in turn

A second change was built and **taken out**: a faulting thread gave up its wait for a block's claim once the block was open
(`VICTORY_FAULT_OPEN_SEEN`). In the player's settings (`VICTORY_CLAIM_PARK=1`, some 125 to 160 parks a frame in the run's port 6
line) a waiter sleeps until the claim is let go, takes it and leaves by the old path; the early leave acted only when another
held the claim again at the wake. The bench showed a tenth at most.

What the record says of those 14.5 ms a frame (all guarded pages, faults that "another opened", window as above):

- 9.15 ms are of the first thread to leave each opening, with no other waiter ahead of it; 5.31 ms of the later ones.
- The waits for the claim fall away smoothly, with no step at the park's 2 ms limit: no sign of a wake that was lost.
- What is left is the time from the wake until the thread has a processor. **Inferred, not seen**: the record holds too few
  looks of the sampler (21 in the window) to say what these threads did. It takes a run with the threads' scheduling.

With the ring not trapped its 10.55 ms of this go with its faults; the other 3.89 ms stay, their cause open.

## Proof on constructed inputs (`watch/table_ring_tests.rs`)

Five threads take tables from the ring at the title's own entry and fill them, write records beside it between each
other's slots, and close lists; a thread submits them while the records round (`Tracked::take`, also between submissions)
and a buffer copy of the ring take what was written; the ring turns. **Every record of every submitted list was in both
copies**, with blocks guarded again at once and with the 3 ms rest. The check fails when it should: with the ring's blocks
left open and called clean, 202,697 records were missing.

Cost, `quick` build, 12,000 tables of some 240 bytes a frame, 6 threads beside keeping processors taken, three rounds an
arm:

| Rest after a write | Ring open | Write faults in the ring, a frame | Thread ms allocating and writing, a frame |
|---|---|---:|---:|
| 3 ms (as played) | off | 133 to 136 | 3.06 to 3.17 |
| 3 ms | on | 0.2 | 2.21 to 2.34 |
| none | off | 234 | 3.60 to 3.93 |
| none | on, the block being filled alone kept open | 14.1 to 14.6 | 2.64 to 2.76 |
| none | on | 0.4 to 0.5 | 2.29 to 2.44 |

The block ahead is kept open so that the ring does not lean on the rest's clock: a guard on it between its opening and the
ring's arrival faults every thread that gets a table there. With the rest as played the bench shows no difference; in the run
1.34 of 33.6 blocks a frame took the ring more than 3 ms. On the bench, 44 blocks a frame are opened ahead in 0.15 ms.
Faults beside the ring stayed at 40 a frame (48 with no rest) and no record was missed in any arm.

## What to look for in the next run

- `read.py`: few faults in the ring (the heap's bytes 11 to 27 MiB), where there were 61.5 a frame and 15.1 ms. Judge by the
  recording threads' time, not by the faults alone: what the openings ahead take is in no fault.
- The port 6 line: blocks of the ring opened ahead (some 34 to 48 a frame, inferred) and the milliseconds in them.
- The "watch path" line: MB copied in 0-16 MiB (the ring), which was 3.8 to 5.6 MB a frame in the run.
- The picture unchanged.

15.1 thread ms a frame of the recording threads is what the run spent in the ring's faults; what of it the frame gets back is
**not measured**.

## Not done

- **The ring is still asked about, compared and copied.** A block is written once a turn, and the buffer copy still sends
  3.8 to 5.6 MB a frame of the ring to the card (game log). Leaving the ring out needs to know that no program reads it
  through the buffer (inferred, not shown).
- **The records round over the ring through renderer port 2's marks** was not taken: that all the title's writes of records
  are marked is not proven.
- **The records in front of the ring** (32.7 faults, 1.7 ms) stay as they are: the guard there saves comparing 11 MiB a round.
- **The views pass** that the long frames wait at is another cause (threads blocked making buffer slots; which lock is not
  measured).
