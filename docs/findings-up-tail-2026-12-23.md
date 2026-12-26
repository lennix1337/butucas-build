# The p95 tail: what the chain waits for in slow frames (23 December 2026)

No game run. Code, flight records of 20/12, player and capture logs of 19/12, the title's code, one test on the card.
Follows [cpu-chain](findings-cpu-chain-2026-12-22.md) and [line-spikes](findings-line-spikes-2026-12-22.md).

## The decoration bake's wait (built, on)

A list thread stood 5 to 40 ms for the card at a bake in 9 of 39 frames of 40 ms or more (13 chunks, 412 ms, at the
upload's own submission; 3 chunks, 108 ms, at the settle before it; records of 20/12).

**What the wait is for** (read): not the copy. The upload list is on the queue before the bake's list, and before
every list sent later: the order alone shows them the bytes. It is for the **descriptor**: the card reads a slot when
it runs a list, so a slot pointed at a new texture now is read by the lists already in the air before the upload that
went behind them. Where no slot is pointed elsewhere and no view is made again, nothing needs the wait.

**How often a slot moves** (counted: the last `decoration bakes' sources, since the start` line of each of the 61 newest
capture logs that have it): 10,596 bakes, 88,366 sources; 18,668 held other bytes (uploaded into the texture the slot already
shows), 590 were textures the host writes and not yet shown, **1** showed another view. These lines count after the
old settle, which may have moved slots before the count; and they do not count the slots the pass over the queue
publishes with the bake's. So how many of the waits go is **not measured**.

**Bakes with new textures still wait, and they are likely the slow ones** (read, and counted). A flip still in a list
not yet submitted is promoted into the bake's publications; such a slot shows the neutral or old view until then, so it
moves and the whole line is stood for, as before. So is a new slot the pass over the queue serves. The same 61 logs have
9,315 slots promoted over 1,120 flushes that had work (`promoted_from_lists`, the last power-of-two line of each, so a
lower bound). For the chunks that waited at the settle before the bake, leaving out the settle for unsubmitted flips
only moves the wait behind the upload when a promoted slot moves. **No p95 gain is claimed** until a run shows
`bake.sent_unwaited` and the card-wait spans at bakes in frames of 40 ms or more. Removing that wait needs the texture
uploaded and its slot published before the composition (the hook below), or a descriptor of its own for the bake's list
and those after it, so that no list in the air sees the change; neither is built.

**Built.** `Host::execute_unwaited`: the upload goes as a flight and the bake waits only if a slot it publishes shows
something else (`bake_slot_published`), one of the bake's sources has a flip still waiting (its upload put off or
on another list), or a view waits to be made again. With a compute queue (`VICTORY_ASYNC_COMPUTE`, off) every upload is
waited for as before: the order shown here is the direct queue's. A slot the bake's sources miss, whose upload was
submitted while the flush settled, is no longer shown before the bake unless something else waits. The lists in the air keep their own
allocator (up to 8 upload lists, let go once a frame after their flight). The settle before the bake no longer runs
for flips of lists not yet submitted, which no settle can apply.
**Shown on the card** (`upcheck::a_list_sent_behind_an_unwaited_upload_reads_its_bytes`, relay on, 12 rounds): the
reader was sent with the upload still in the air every time, and read the upload's bytes every time.

**Named option, off:** `VICTORY_BAKE_WAIT_SOURCES=1`. Waits only where one of the bake's own sources moves; the other
slots are shown when the upload has run, and the settle before the bake is left out. It relies wholly on
`bake_sources` finding every slot the draw reads; a wrong bake stays on a face for the scene.

**A run reads:** `bake.sent_unwaited` (waits gone), `bake.waited`, and `bake.waited_for_others_only` (what the option
would remove). They are in the `counters/sum:` part of the log's periodic `flight:` line and in the flight records
(recorder on, the default).

**Before the bake (read in the title's code):** a ped's composite object is made with the lists of decoration ids,
and is composed by one function, at once and again each update until done; it looks the ids up, takes the textures
and emits the layer draws. So the ids are known when the object is made. Uploading then would want a hook there and
the way from a texture to our resource; not built (nothing says the upload, rather than the wait, is long).

## List chunks of 8 ms or more with nothing inside

- None of the records read has processor time or stacks (`ran_us` absent). The sampler that takes the
  stack of a chunk stood 8 ms, and the fault and commit series, are built and have never recorded. **The cause is not
  known**, and nothing was built.
- They come in bursts where there are many: the two `severe-drop-2` records have 96 of 99 and 125 of 132 chunks of
  8 ms or more overlapping another list thread's, at 41 to 48 s and 102 to 110 s (inferred from the time: world
  entry). All six list threads are busy (5.9) and 8 to 10 recorded threads in all, against 6 at random instants; the
  title's own threads are not in the records.
- They do not end together on one event: 23 of 99 and 25 of 132 end within 0.2 ms of another, and no one span of
  another thread ends with more than 5 of them. So one lock let go by one holder is not what most of them are.
- Left: page faults at first touch, threads without a processor, the driver. The next record's stacks say which.

## The line while it gathers what to ask (3.8 ms at p90 to 95, no span inside)

Read with the player's switches: no lock waited for and no kernel call of ours but these. `rt::heap_submission_boundary`
(takes the ray tracing heap slots' lock, held by whoever makes a view there; only with rays in the submission);
`copy_spans` (walks the lists' summaries, grows tables kept between submissions); `gather_ranges`. Mips and pieces
are off. Candidates: that lock, page faults, preemption. **The parts are now spans whenever the recorder is on** (they
were behind `VICTORY_SUBMIT_GATHER_FLIGHT=1`, which now only adds the clock anchors), the lock's included.

## The stale pass

Its parts are now written for a pass of 2 ms or more (was 4). **None of it can wait for the next frame:** it is over
the ranges this submission refreshes, the bytes its lists are about to read (rule 1).

## Sending ready lists while the line stands (design only)

`queue/behind.rs`: when the oldest head stands for a translation and its first lists are translated
(`Work::ready_prefix`), take those off as a submission without the head's signals, waits and present, and leave the
rest as the head. `execute_parts` and `split` already cut a set of lists at a place. Each cut is one more group, which
asks the write watch, sends and lands by itself (joining groups was worth 0.77 ms the other way). Not small, so not
built. **It is decided by `line.stand_lists_ready_prefix_us`: build it at 2 ms a frame or more**, the model's low end
(2 to 3.4 ms of p95).
