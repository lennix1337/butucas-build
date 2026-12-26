# The line's frames over 50 ms: the stale pass and the submission lock (22 December 2026)

No game run. Read from the code and the flight records of 20/12 (five of the CPU chain note and
`flight-22300-freeze-6`); the records have 32 rings, and the pools' helper threads have none. Nine frames of
50 ms or more in the five ([findings-cpu-chain](findings-cpu-chain-2026-12-22.md)). Nothing below is measured
in the game: the two changes are on by default and each has a switch.

## The submission lock: a list thread stands for the card with it

All waits of the submitting thread of 2 ms or more for the lock, six records: 44, 550 ms. In 43 a list thread
stood for landings with the lock held:

| What the list thread did | waits | ms |
|---|---:|---:|
| its own synchronous submission: the texture bake's upload list (`execute_sync_internal`), which settled all flights and waited for the card under the lock | 33 | 419 |
| `settle_for_fence` (the bake's, or a wait for dynamic slots; the record does not say which) | 10 | 128 |
| other (`submit: sending`) | 1 | 3 |

Neither needs the lock for its order.

- **The settle** (`VICTORY_SETTLE_UNLOCKED`, now on). The lock is taken to count what is in the line, so that
  no submission is half prepared, and let go before the wait. The relay does the landing and never takes the
  lock. On return the same things have landed as before. It was off for "noise" (lock1-1127-1716), a run in
  which only submissions held the lock.
- **The bake's submission** (`VICTORY_SYNC_FLOWN`, on). The upload list goes as a flight (`execute_own`, the
  path the present's copy takes) and the caller waits for `landed_total` to reach what was in the line when
  its flight was in it. The line lands in order, so on return the list and all before it have landed, as
  before. The list is on the queue before the wait, and the title list that samples the textures is submitted
  after the return: the card's order is the queue's. What the submitting thread sends meanwhile goes behind
  and is not waited for. A list with read-backs takes the old path (an own flight does not do them).
  `publish_uploaded_slot` and the drop of the bake's kept textures happen as before after everything sent
  before the bake has landed; lists sent after it may be in the air, as they already could be the moment the
  old path let the lock go.

**The bake's flush settles once** (it looped, up to four rounds, while
`needs_gpu_settle_for_bake` held). That test stays true for flips of lists not yet submitted, which no settle
can clear, and for flips born of what is submitted during a wait. With the lock held a later round found
little (once in these records: 9.7 ms, then 10.7 ms); with it let go the submit thread runs through every
wait, and each round could have been a whole landing on the list thread. Now: one settle for what is in the
air when the bake comes, then the pending flips are promoted as before. A flip that moved from pending to
`FLIPS` during the wait is of a list already submitted: a source of the bake that has one is published with
the others (`HostHeap::flip_waits`, `bring_bake_sources`), without a second upload, after the bake's own
wait, which counts the line under the submission lock and so lands behind that list; other such flips are
applied by the `texture_slots_flip` that ends the bake. Where the bake records nothing and publishes nothing
there is no such wait: its sources need none, and a view to be remade (levels on demand, off in the launcher)
is settled for (`remakes_wait`). Without this a source could have been left on the neutral texture in a bake
that is made once. `VICTORY_BAKE_SOURCES=0` has no such look at the sources.

Lock order, unchanged in kind: `BAKE_UPLOAD` (bake.rs) then the submission lock (inside `execute_own`, let go),
then `LINE` (the count), then a wait on `LINE_LANDED` with nothing held but `BAKE_UPLOAD`. The relay takes
neither `BAKE_UPLOAD` nor the submission lock, so no cycle. A settle: submission lock, `LINE`, both let go,
then the wait.

**Predicted:** the line's 16 to 33 ms of lock wait in four of the nine frames goes. The list thread still waits
for the landing, and a frame is not shorter than its busiest list thread (38, 44, 50 and 58 ms in those four):
the 50.4 and 61.8 ms frames are the ones that may come under 50 ms; the other two get shorter at most.
The list thread that bakes may wait longer than before for its upload: what the submit thread now sends during
the flush's wait is in the line ahead of it. The card runs that work before the bake's list either way (it is
earlier in the title's order), but the lists the same thread translates next start later. So the two frames are
a "may", and the next record must show the bake's two waits.

## The stale pass: it read what was left on the card

`Shadow::update` leaves out pieces that lazy landing left on the card (`lazy::held_in`);
`merge_under_writes_with` did not. Their pages are `PAGE_NOACCESS`, so the read faulted and landed them: a
fetch from the card on the submitting thread (or a helper of its pool), behind all that was given to the card,
with the submission lock held and the copy's merge lock held for writing. With `LAND_ONLY_READ` (launcher) each
touch also kept that 64 KiB from being left again.

- In the records: passes of 17.9, 18.0 and 14.8 ms are 7 to 8 spans of `a fault looked at` on the submitting
  thread of 2.5 to 3.5 ms each (17.8, 17.8 and 14.7 ms of the pass). Proven.
- The passes of 65 and 58 ms (the 106 and 101 ms frames) show no fault on the submitting thread; the pool's
  helpers have no ring, and no other wait in the code holds a title read that long. **Not proven.** In the 106
  ms one the relay's merge took the same 66 ms: it takes the merge lock the pass holds, which is the wait, not
  a second cause.
- Release logs of 19/12 show the same signature in other runs: seconds in which the pass's page loops take 50
  to 80 ms a frame and all of it is "reading title memory" (comparing under 1 ms).

**The change** (`VICTORY_UNDER_SKIP_LEFT`, on): the pass takes the left pieces out of its ranges. Exact: a piece
is left only when title memory and the CPU's side hold the same of it and nothing of it is to go up
(`lazy.rs`), and any access since would have landed it, so the comparison would have found no run, and what it
would have sent up is cut anyway (`lazy::cut`). A piece another thread leaves there after the look is read as
before (a fault lands it). No lock is added: `lazy.runs` is taken and let go before the merge locks.

**Predicted:** the passes made of lazy landings go (three proven, 50 ms together; in the 65 and 58 ms ones if
they are of the same kind, which the new record says). Cost: an atomic load a call, a short lock where a copy
has something left.

**No bound on the pass's work a submission.** What it does is put into the copy the title bytes that this
submission's lists are to read; left for later they break rule 1 of the frame, and the only other way there is a
settle of the flights, which is the longer wait. With the fetches gone the pass is the pages the title wrote
(about 100 a frame in the release logs of 19/12, about 2 ms of thread time).

`claude/open-faults` changes `lazy.rs` (what a piece may be left for, and kernel writes), `lazy/aliased.rs` and
`watch/writing.rs` at the same time; here `lazy.rs` only gains a span in `land_found`. Its rule that no piece is
left under a kernel write keeps what the skip stands on.

## A list thread busy 100 ms

One frame (101 ms at 933 s of the 22300 record): one translation chunk of 91 ms with no span inside, two
`ID3D12GraphicsCommandList::Close` of 29 and 34 ms on other list threads, and pipelines being made in that part
of the run (the log's `cause=pipeline`). **Cause not proven; nothing built.** The list spans carry the thread's
time on a processor since 22/12, which says whether the thread was blocked. The other two frames (57 and 110
ms) have the six DirectStorage threads and all list threads busy at once: load, no single stall.

## In the flight record from now on

- A stale pass of 4 ms or more: `stale pass: ...` numbers (copies, calls, pieces left on the card and not read,
  stale pages, us asking, finding, waiting for locks, page loops, reading, comparing, noting).
- Spans: `a touch lands what was left on the card` (any thread), `waiting for a copy's merge lock`, `waiting for
  a pool's turn`, `a pool's last jobs`. Counter: `lazy.landed_at_a_touch`.

The next record of a severe drop should show: no `waiting for landings` of a list thread inside a `submit: the
submission lock` of the submitting thread; no stale pass over 5 ms with `pieces left on the card` above zero;
and if a long pass remains, which part of it is long.
