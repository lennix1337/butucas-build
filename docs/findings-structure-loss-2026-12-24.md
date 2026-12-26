# What makes a ray tracing structure go missing (claude/structure-loss, 24/12)

Code, the title through the decompiler and logs that exist. **Not compiled, not run, no card.** Goes on top of
[the clean log](findings-clean-log-2026-12-24.md): that one builds anew what is already missing, this one is about why it
went missing.

## The cause: a compaction copy refused

- [code, the title's] Its compaction step reads the size the card wrote two frames or more after the build, allocates that
  many bytes and queues the copy. Two frames after that it **frees the source**, whatever became of the copy. It reads again
  later only when the size was under 65 or the allocation failed.
- [code] `rt/calls.rs::copied` refused the copy when the size was not certain at the call: a build or update of the source
  still waiting for its list's translation (lists with work of ours are translated at their submission, `THIN_VERIFY`), or
  the card's answer not landed. At the translation it refused again when an update of the source had been translated, or was
  waiting, since the call: it asked for the very same recording, and an update in place is a new one.
- [data, census logs `at-1-1219`, `au-1-1219`, `rt-host-census-1214`, older builds] Refused for "size or source recording
  unavailable": about 2.0, 1.7 and 2.3 % of the compaction copies (sums of the per-frame figures), in 9 of 62, 16 of 63 and
  41 of 248 report lines. "Copies without a source": 0.1 to 0.45 %. Which of the two halves (waiting writer, unlanded answer)
  is the larger is **not measured**.
- [inferred] Today's missing structures are such destinations. Their refusals (`E-GPU-RT-STRUCTURE-NO-ROOM`, `a build`, no
  range; 51,968 bytes in one opening) are of ranges smaller than the structure's own full size, and the title makes a range
  smaller than that only for a compaction's destination: the prebuild answers the host's sizes, so a full build fits its range.
- A structure that is updated came back every frame as a refused update (clean log). One that is never updated stayed missing
  for the rest of its life, **with no line**.

## The mend

Bottom levels only; a top level keeps the exact identity and the old refusal, now with its line. It needs
`VICTORY_RT_HOST_LEASE_FALLBACK=1` (in the player's defaults, off in code): the source's size does not fit the title's range
of the compacted size, so without a range of ours the copy is refused as before (`NO-ROOM`).

- Size not certain at the call: the copy goes into a range of ours of the source's size (the larger of the standing and the
  waiting one). D3D12 guarantees a compacted structure is no larger than its source, so nothing can overflow, and the
  structure holds the same triangles. No size is guessed and nothing is tried again.
- At the translation a bottom level source counts as the same when its address and terms are, it is no larger than was
  allowed for, and the title has not given its memory back since the call (`Pending::released_since`: else whatever was
  built at that address by then would pass for it). After an update in between (`CompactTicket::same_place`) a range of the
  source's size holds any result; a range of a compacted size is used only where the standing record still has that size
  (D3D12 does not say an update keeps it; with `VICTORY_RT_UPDATE_PLAIN` the record keeps the build's). An update the title
  calls after the copy but sends to the card before it, not yet translated, is not seen there: it rests on the same "an
  update keeps the size" as `plain_update` does.
- The early overlap check against the title's range at the destination is gone: with the source's size as the length it
  would have refused a destination that ends where the source begins. The check against the range written stays.
- D3D12's guarantee read in its specification (`CompactedSizeInBytes`: a compacted structure takes no more space than the
  one it is made from).
- Cost: such a structure holds its uncompacted size (compaction is to about 1/2.4 overall, an older note) until the title
  frees it. About 2 % of compactions. Card time and memory **not measured**. The census's "compacted to" MB counts such a
  copy at its source's size.
- No switch of its own.

## Every path on which a structure is lost

"Line" is what a run now says. `E-GPU-RT-STRUCTURE-LOST` carries `why` and `nth` (1st, 2nd, 4th ..).

| path | how often | now |
|---|---|---|
| compaction copy of a bottom level, size not certain | about 2 % of copies (above) | **mended** |
| compaction copy, source still only waiting for its first translation; a top level's size not certain | not measured apart | line |
| compaction copy, source updated or waiting at the translation | counted as "copies without a source", 0.1 to 0.45 % together with the next two | **mended** |
| update with nothing standing | every frame for one structure | clean log: full build |
| compaction copy, source never recorded or already gone (refused or freed earlier) | not measured apart | line |
| compaction copy, source built without compaction | 0 in the three logs | line |
| compaction copy, no place for the destination (no lease: `LEASE_FALLBACK` off, a standing record too small, no buffer) | 0 lines of a too-small copy today | `NO-ROOM` or line |
| build, title's range too small and no range of ours | 25 of 37 openings (the update above) | `NO-ROOM` |
| build, address in no block of ours, or its span not mapped | no block: 0 in the three logs; span: not measured | line (was silent) |
| description or a buffer with no host copy | "0 builds refused" today | line (was a count) |
| no scratch, upload, decode or instance buffer; no instance array | not measured (0 "buffers not made" today) | line (mostly silent before) |
| list not ours | 0 today | line |
| range changed while one was chosen; update of another layout (lost until its next build) | not measured | line |

Not losses, and silent: the title freed or reused the destination since the call; a later list's structure already stands
at the address (the earlier frame's build is dropped where it cannot be recorded, "behind a later list's, dropped"); a
prebuilt structure ends with its streamed memory when the title's pager takes it, as on the console.

Left as it was: a source freed by the title before the copy's list is translated is still lost (it would need the list to run
two title frames late; it has a line). With `BLAS_LEASE_BUILD` off (the code's default; the player's defaults have it on) an
update of a compacted structure whose copy still waits is refused, and the refusal ends the waiting copy too, with no line of
its own (the update's `NO-ROOM` says it). A build description whose destination cannot be read is skipped silently: there is
no structure to name.

The inference above that only a compaction makes a range smaller than the structure rests on the title's prebuild being
answered with the host's sizes (`rt/describe.rs::prebuild`). The clean log's page says the ranges are sized by the console
builder's answer; with host ray tracing that hook does not answer. Not settled by a run.

## With the clean log's patch

Apply `clean-log.patch` first (its `docs/tried.md` hunk does not apply on card-floor's head: add its line by hand), then
`structure-loss.patch`. Nothing of the first is repeated. In the second, the `built()` refusal arm it had touched by context
now names unplaced and unmapped too.

## To check when the PC is free

1. `cargo clippy -p victory-gpu --all-targets --locked -- -D warnings`
2. `cargo test -p victory-gpu --lib --locked -- rt::`
3. `cargo test -p victory-core --lib --locked errid`, `cargo xtask policy`
4. In the next game run that is allowed: `grep -E "E-GPU-RT-STRUCTURE-(LOST|NO-ROOM)" game.log` (expected: none). On a
   diagnostics build with `VICTORY_LOG=warn,victory_gpu::rt=debug`: "compacted into their source's size" above 0, "source not
   recorded yet" and "copies without a source" at or near 0, "updates without a structure" 0.
