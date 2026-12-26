# Our own reads and copies, away from the command that uses them (claude/early-copies, 24 December 2026)

No game run, no build, no replay (the PC was in use). Code of `claude/card-floor`, the two recorded frames read by script
(turning with rays `rec\turn-card3-1120`, street `rec\r1219b`, two title frames each) and the log of one live run of the
same day. Scripts: `D:\VIctory-data\pc-game\early-copies`.

The question for each place where the layer reads, copies or bounds memory somewhere else than right before the title's
command: can anything write those bytes in between?

**The recordings are not the player's configuration.** A frame is recorded with `VICTORY_NATIVE_R2=0`, and the player runs
with `2` (`apps/victory/play-defaults.txt`). The card fills out of the card's own heap and
`VICTORY_PLACED_NO_BAR_READ` do nothing in a recording; the one fault below lives there and was found by reading.

## Found: a copy left to the card, read on the processor in the same submission (likely; mended, not compiled)

- The console: the title's list copies a small buffer (constants, for the most part) and a later draw or dispatch of the
  list reads what was copied.
- Ours [code]: the copy is made on the card at its place, and title memory takes it at submission, so that a later step
  that reads it on the processor (a constant buffer of a table, a texture's staging, rect vertices) finds it
  (`host/place.rs`, head of the file). With `VICTORY_PLACED_NO_BAR_READ` (on for the player) a source in the card's heap
  is no longer read back over the bus, so title memory does **not** take it until the run has landed. A step of the same
  submission that reads the destination then reads the bytes of the copy before. Where a flight in the air writes the
  destination the reader waits, and after the wait it still reads the landed, older bytes; a submission cut behind the
  copy's list (`cut_for`) is safe, as the reader is then in a later submission.
- Seen [log, live run of 24/12, one report line]: a frame has 25 copies at their place, all out of a card source, and 155
  constant fills made on the processor beside 70 made on the card. How many of the 155 read such a destination is not
  counted anywhere. The run of 3/12 that turned the switch on counted 19 to 20 reads left out a frame
  ([findings](findings.md), "`VICTORY_PLACED_NO_BAR_READ`").
- Not seen [data]: in the recordings title memory takes every copy (no card heap), so the fault cannot show there. They do
  show that table constant buffers read these destinations (61 and 51 table slots filled by the card's steps in two
  frames).
- Cost: no card time. In the picture, constants of the frame before where it happens.
- No guard elsewhere [code, second reading]: a view over the destination is refused and filled (`card_steps::views`); the
  card's steps refuse only for a step **they** took behind the copy, and a fill left on the processor behind a copy at its
  place is not looked at (`card_steps::plan`, last loop). A root view does not come here: it is a card fill (probe-life).
- Mend: the copy is remembered, and made in title memory just before the first step of the submission that reads or writes
  where it writes (`pay_owed`, `host/deferred_work.rs`). `VICTORY_PLACED_OWED=0` is the old way. Only the copies that
  write into what the step asks for are made (and earlier ones under them); the title's memory copies say what they read
  and write (`HostList::defer`), so they do not call in the rest. The frame-rate lines say how many were made ("copies
  left to the card that a step of the submission needed in title memory"), in every build. That line is the measurement:
  it counts copies a step read or wrote over, and if it never shows with `victory_gpu=info`, the fault never happened.
- The processor's cost is those reads over the bus. Their number is unknown until that line is read. The run that turned
  `VICTORY_PLACED_NO_BAR_READ` on gained 2.4 ms of processor time a frame by leaving out 19 to 20 reads a frame.
- The first mend (same day, never run) made every copy owed when any one was asked for, and at every `CopyMemoryToMemoryX` done
  on the processor, and printed its count only in diagnostics and `ab` builds. Corrected by a second reading.

## Cleared, or already mended

| what | where the read stands | what was looked for | result |
|---|---|---|---|
| card fills in front of a list | a list of copies before the list | title copy into the source in the same list | **the fault of [probe-life], confirmed**: 34 copies of 1,210 and 34 of 1,359, 5 buffers. Its patch mends it |
| same | same | title copy in an earlier list of the submission | 46 and 48 copies; each write is followed by a transition and a global barrier before the list ends: right bytes |
| same | same | a shader able to write the source | no UAV descriptor in any heap on any source (0 of both frames); the one root UAV is the layer's own send |
| same | same | the source's title bytes written through another copy | none |
| fills out of the card's heap (probe-life's open end) | in front of the list | a shader of the same list | the heap's part is the title's processor's alone by design: shader writes inside it are not declared at all, and a title copy into it is made on the processor at submission |
| `VICTORY_CARD_FILL_ONCE` | one fill for repeats | other bytes at the repeat | all front copies of a list run at the same moment, and a title copy moves the list's epoch |
| batched argument clamps | at the first execution of the batch | a copy, clear, value write or dispatch and wait between the pass and an execution that reads it | 264 and 197 passes, 7,670 and 5,380 executions: none (run again by the second reading: the same) |
| the card's steps (`VICTORY_CARD_STEPS=2`) | a list in front of the submission | their sources written later in the same submission by a title copy; a UAV view on a source | none (6 lists in each recording; 20 and 21 source copies, no UAV view over any, no root UAV); the plan cuts or refuses behind a copy at its place |
| vertex, index and copy-source reads | at the command | written earlier in the submission through another copy, by a title copy or by a shader | none of 1,726 and 1,684 bounded reads (title copies); none of the bytes read lies under a UAV view of another copy (832 and 660 view ranges) |
| vertex, index, argument buffers | bound to the host copy | a scratch copy of ours | there is none |
| UAV counters | | a copy of ours | no view has a counter resource |
| the title's compute queue | | our copies on another queue | `VICTORY_ASYNC_COMPUTE` is off for the player |
| alias copies in the prelude [code] | before the list | the list writes the source first | such a list records the copy in place (`wrote_in_list`), and a later write of the source changes its state, which records it again |
| ray tracing inputs [code] | decoded by a pass at the build's place | read early | read at the command, behind a UAV barrier |

## Open, none seen

- [code] A refresh of **another** copy of the bytes of an owed copy reads title memory before the copy is in it, and is not
  asked (only the copy's own destination is safe: its bytes are on the card). Asking at each of some 20,000 refreshes a
  frame was not judged worth it: no read of the two frames goes through a second copy.
- [code] The answers kept per list epoch (`ROOT_CBV_SEEN`, `fill_scratch`'s `filled`) are not dropped by a shader write.
  A list that binds a constant buffer, writes it with a dispatch and binds it again gets the first copy, also with
  probe-life's patch. No constant buffer of the two frames has a UAV view.
- [code] probe-life's `fill_at_place` moves its source from copy source to common. A source a shader of the list wrote is
  in the UAV state instead. No case in the two frames.
- [code] A table constant buffer is read from title memory at submission: bytes a shader of the same submission writes
  would be a frame old. A capture does not say where those fills read.
- [code] A geometry transform of a bottom level is read at the build call, not when the card runs (counted: "changed since
  the call").
- [code, log] A title copy into a buffer the card has no copy of is made on the processor at submission, also from bytes
  the card writes (2 to 3 copies a frame live). No wait for flights in 79 report lines of the live run, so their sources
  are likely the processor's.
- The instance table of a top level is built at recording; a bottom level recorded after it and run before it was not
  looked into.

[probe-life]: findings-probe-life-2026-12-24.md
