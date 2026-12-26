# claude/late-session (22/12): what the card waits for at the end of the 36-minute session (records and code; no run)

Four flight records of the session of 20/12, by their place on the recorder's clock: `severe-drop-3` (470 s),
`severe-drop-4` (930 s), `freeze-5` (1,130 s) and `freeze-6` (2,200 s), with the player's log. The submitting
thread's ring holds the last 8 to 11 s of each; the card is stamped one frame in four.

## The card's idle, stretch by stretch

Every stretch over 1 ms in which the direct queue had nothing, in ms per stamped frame, over the part of each record
that the list and submitting threads' rings cover (930 s has 1.4 over its whole 20 s of card record):

| | 470 s | 930 s | 1,130 s | 2,200 s |
|---|---:|---:|---:|---:|
| idle in stretches over 1 ms | 0.6 | 0.2 | 0.1 | 10.5 |

At 2,200 s almost all of it ends with "our sends", the first list of a submission: the card waits for the next
submission to be prepared. Of the 10.5 ms:

- **4.6: the submitting thread waits for one list chunk still being translated** (chunks of 3 ms or more).
- **4.6: the submitting thread's job for that submission and the send**, with the card already empty (asking,
  refreshes, the stale pass; at 470 s the same work runs beside a busy card).
- 0.5 the thread in another job, 0.8 the rest (the title not having called: 0.1).

It does not stand for the card, a fence or a landing there. The landing is slow at the same time, but the
card's stretches do not end with it.

## What stalls

| | 470 s | 2,200 s |
|---|---|---|
| list chunks of 10 to 30 ms | 2 in 239 frames | 273 in 264 frames |
| list chunks of 3 ms or more, own time a frame | 3.5 ms | 22 ms |
| all list translation, summed over the threads | 98.6 ms | 100.7 ms |
| host list resets of 3 ms or more | 9 | 264 (10.8 ms a frame); the median stays 10 us |
| relay's merge of fetched pieces, p50 / p90 | 0.3 / 3.2 ms | 3.3 / 11.1 ms |

- The translation's total is the same; it is one chunk a frame that takes 15 to 20 ms where the same kind takes
  about 4. 258 of the 273 end in the list's `Close`, which itself takes 0.04 ms: the time is all before it, in
  the chunk's other calls, with no span there, and these records have no processor time.
- Part of the merge's growth is bytes (fetches of 2 to 3 ms: 5 early, 378 late); at the same fetch time it is
  about 1.3 times slower.
- **The resets are not allocator resets.** `HostList::reset` lets go what the list held, gives its scratch chunks
  back and recycles the D3D12 list; the allocator is reset at the list's next begin, on the recording thread
  (`host/allocators.rs`). What a slow one stood in is not in the records.
- Per operation the submitting thread's work did not grow much (asking the write watch 0.39 to 0.42 ms a job,
  refreshes 0.40 to 0.52): no table or list walk that grows with the session shows.

## Which chunk it is: the last submission before the present

Read from the same records, event by event (title calls, list chunks, the submitting thread's jobs):

- At 2,200 s, 91 % of the 360 list chunks of 10 ms or more begin within 0.5 ms after a title
  `ExecuteCommandLists` (random instants: 7 %). So they are words that **waited for the submission**.
- Of the 215 that begin within 0.15 ms of a call (where the submitting thread's record covers), 209 are followed
  within 1 ms by that thread's next job, and in 198 of those it is the **last submission before a present** (in
  the line's order; in the title's own calls it is usually a few before the frame's last, since the line joins).
- The same place in the other records, the chunk of 1 ms or more that the last submission before the present
  starts right after: 930 s, 125 of 309 frames, 4.0 ms in the median (82 begin after a call); 1,130 s, 68 of
  304, 2.7 ms (26); 2,200 s, 240 of 264, **16.8 ms** (196). At 470 s the line hardly stands there (16 of 239),
  being behind the present and the card.

Why words wait for a submission (`list/thin.rs`): a stream that holds work of ours (`list::external`) or upload
memory of its own (`allocate_upload`) can be run once, so it is translated only once submitted (`run_once`); a
list whose descriptors changed by the submission is translated anew. The old records do not mark which this is.

**Candidate: the upscaling's list.** The session had DLSS and frame generation on. The upscaling is
`list::external` work, and a frame's upscaling comes near its end. It runs on a list thread inside `translating a
list's calls`: the inputs' preparation, the wait for Streamline's calls, `slEvaluateFeature` and the frame
generation snapshot, none of which had a span or a timed call. The log has Streamline's
`slEvaluateFeatureInternal` warning `Exceeded VRAM budget` from the thread ids of all six list threads (from
2,139 s of Streamline's clock) and the layer's `frame generation is on with the card's memory past its budget`.
Time inside NGX or the driver on a full card is a way for one chunk a frame to grow while the sum of translation
does not. **Not proven:** no record says which list held the upscaling, and the card's idle began (2,034 s)
before the card was first over its budget (about 2,126 s).

## Scene and state

The last record's history, a second at a time:

| seconds of the run | frames a second | submissions a frame | compute queue, ms a frame | card idle, ms a frame |
|---|---:|---:|---:|---:|
| 1,650 to 1,900 | 30.1 | 13 | 8.8 | 0.4 |
| 1,960 to 2,040 | 25.0 | 23 | 9.7 | 1.6 |
| 2,040 to 2,100 | 23.7 | 21 | 13.7 | 7.2 |
| 2,100 to 2,210 | 23.7 | 17 | 15.4 | 11.2 |

**Scene:** the first fall, 30 to 25, comes with more submissions and more card work and a card that hardly waits.
The compute queue's time then grows from 9 to 15 ms, and live geometry pieces go from 25,070 (about 1,900 s) to
116,686 (the log's last count). The idle comes on top, from 2,040 s.

**State, proven: the layer held itself short of PC memory.** `freeze-6` lists `VICTORY_SPARE_LOW=on` and
`VICTORY_POOL_MAPPED_PRESSURE_ZERO=on` among the switches read; the three earlier records list neither. Both are
read only inside the pressure branches (`retire_queue.rs`: `if pressured { trim_spare_chunks() }`; `pool/mod.rs`:
`pressure && mapped_pressure_zero()`). With it, the sweep's residency step went from 0.01 ms to 4.5 ms in the
median (18 at most), once a second.

- It enters at 3 GiB of RAM free or 4 of commit left, and leaves only at 5 and 6 (`residency.rs`). The log has
  3.2 to 4.2 GiB free from 1,938 s to its end and never under 7 GiB of commit left: it was the RAM, and from
  there on the 5 GiB to leave it never came. When it entered is not known (after 1,130 s).
- Each second it then drops the spare scratch, upload and read-back buffers that nothing took since the second
  before, idle lists over 16 MB of upload memory and idle allocators down to 8; it makes no heap block ahead
  and, with the launcher's switch, keeps no empty mapped block.
- **That this is what stalls each frame is not shown.** The long chunks and resets are spread evenly over the
  second after a sweep's step, so the step itself is not their trigger.

**State: the card's memory.** It was at 87 % of its budget at 913 s with nothing of the above. The first "over
budget" is at about 2,126 s; the card's idle stretches begin at 2,034 s and stay from 2,055 s. So crossing the
budget did not start them; it may still make driver calls slow afterwards.

What a full card changes by the code: over 80 % of the budget, no new scratch chunk in card memory (the PC's
memory, read over the bus), no window in card memory, idle indirect scratch let go after 10 s and not 30; over
85 %, unused card scratch spares freed and arenas left at normal priority; at 100 %, every card scratch chunk
destroyed when given back and no empty block kept. None of these is a creation each frame by construction.

## What stays possible for the two per-frame stalls

(a) what the pressure mode lets go and the frame makes again; (b) driver calls slow on a full card; (c) page
faults with 3 GiB free; (d) a lock or a thread without a processor; (e) for the long chunk, our own work in the
list it translates, the DLSS evaluation on a card over its budget first. The records cannot tell them apart.

## Built: what the next long session records (on, no switch)

- Every second of the dump's history: RAM free, commit left, the process's page faults, the card's use and
  budget (the freeze sampler's last, no new driver call), and whether the pressure mode is on.
- A driver call of 1 ms or more is a span under its name (`freeze::call`), and more are timed: every committed
  buffer creation, `CreateCommandAllocator`, the resets of an allocator and of a list, the releases by the
  sweeps, by a reset and of host lists let go. Those of 5 ms or more are also named in the player's log
  (`slow_calls` of `E-GPU-PERF-DROP`).
- A host list reset of 5 ms or more says its time on a processor, as list chunks do.
- Work of ours at a place in a title list is a span, `work of ours in a list`, with processor time from 5 ms on.
  The upscaling is `the upscaling of a list` inside it, and inside that `DLSS: the inputs prepared`, `waiting for
  Streamline's calls`, `waiting for a Streamline frame token`, `slEvaluateFeature` (a span from 1 ms, in the
  log's `slow_calls` from 5) and `frame generation: the inputs' snapshot`; a texture Streamline's side makes is
  `CreateCommittedResource (a Streamline texture)`.

**How to read it.** Press F10 while it is slow (or take the severe-drop or freeze dump), then
`python -I scripts/flight/summary.py <dump>`:

1. In the per-second table, the second `idle` rises: does `PRESSURE` appear then (a), is the card over its
   budget then (b), do the faults jump (c)?
2. `resets of host lists of 5 ms or more` and `list chunks of 5 ms or more`: processor time near the length is
   work or faults, far under it blocked or preempted.
3. Inside a long list chunk (spans by thread, `victory-list-*`), first: `work of ours in a list` with most of
   the chunk's length is (e), and the names in it say which part; `slEvaluateFeature` long is NGX or the driver,
   `waiting for Streamline's calls` is that lock. `works of ours in lists of 5 ms or more` gives their processor
   time. No such span, or a short one: the time is the translation of the list's own words (the chunk that waited
   for upload memory of its own or was translated anew is not marked).
4. Inside the stalls left: `CreateCommittedResource (...)`, `release of ...`, `reset: ...` name the call. None
   there and little processor time: (d).

## Not done

The pressure mode is left as it is. Its exit at 5 GiB is out of reach for this PC in a long session, and that
is worth changing if the record shows (a); with no gain shown, a memory policy was not touched.
