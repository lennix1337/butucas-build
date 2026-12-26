# How a frame is rendered: the map

Ten parts. Each has the same sections: what it is for, where it sits, threads,
data (where the bytes are), step by step, switches, invariants and races, how
to look at it, costs. Entry points are named as `file.rs::function`, without
line numbers. They were read from the code on 2026-12-01; where a part says
"inferred", check before you rely on it. A statement the code contradicts is
to be corrected in the same commit as the change.

## The path, in one paragraph

The title calls list methods; a call is written down as words (`list/thin.rs`).
Our list threads translate the words into host lists, beside the title's own
recording, and read the title's descriptors while they do. The title submits;
the submission goes into one line (`queue/behind.rs`). The submitting thread
joins submissions, prepares them (refreshes of host copies from title memory,
constants, our own card work) and hands them to the send thread. The card runs
them. The relay lands them: what shaders wrote goes back to title memory, then
the title's fences are set. A present ends the frame.

## Which part to read

| You want to | Read |
|---|---|
| understand the whole, or find a thread or a file | [01-frame-and-threads.md](01-frame-and-threads.md) |
| change a list call, a draw, a dispatch, a barrier | [02-recording.md](02-recording.md) |
| change a descriptor table, a sampler, a constant buffer | [03-descriptors-and-constants.md](03-descriptors-and-constants.md) |
| know when a byte of the title goes to the card | [04-memory-copies.md](04-memory-copies.md) |
| change the line, joining, sends, waits | [05-submission.md](05-submission.md) |
| change copy-back, fences, read-backs | [06-landing.md](06-landing.md) |
| change textures, pools, streaming, memory budgets | [07-textures.md](07-textures.md) |
| change pipelines or shader translation | [08-pipelines-and-shaders.md](08-pipelines-and-shaders.md) |
| change the present, upscaling, indirect work, ray tracing, our passes | [09-present-indirect-rt.md](09-present-indirect-rt.md) |
| build, run, measure, debug | [10-tools-and-debugging.md](10-tools-and-debugging.md) |

## Rules that cost us the most to learn

1. **What the card reads may be written until the list is submitted.** A read of
   ours before the submission is a guess. It has to be looked at again at the
   submission (`VICTORY_THIN_VERIFY`) or made there. Descriptors read too early
   were the meshes, hair and plants missing for a frame.
2. **What the card reads must stay until the title was told the list has run.**
   Telling the title early (`VICTORY_EARLY_SIGNAL`) lets it use the memory again
   while a landing is still to come; that is a second, open flicker.
3. **A picture is judged by what is missing, not by how often it changes.** A
   count of pops takes a plant that is gone for ten seconds for a steady frame.
   Use `absent.py`, and look at the faces: hair and beard go by themselves.
4. **Comments in the code that say "off by default" describe the code.** The
   launcher turns many of those on. `Play-VIctory.cmd` is what runs.
5. **One cause, one switch, one run.** Before a run, write what each answer would
   mean. The flicker of 2026-12-01 took some forty runs; the three that
   settled it (`THIN=0`, `THIN_THREADS=3`, translation at the submission) each
   cut the search in half.

## Open faults and doubts found while writing this

Gone through against the code on 2026-12-22 (what was checked and how:
[findings-open-faults-2026-12-22.md](../findings-open-faults-2026-12-22.md)).

- On a card that is not AMD an indirect dispatch of more than 65,535 groups in x
  loses its tail (09, `indirect.rs::widest`). The title's tile lists are one group
  per 8x4 tile, so this takes a scene of more than 1080p's pixels. The captured
  case is a 2560x1440 scene: 1440p output with DLAA or no upscaler, and 4K output
  with DLSS quality or no upscaler; larger scenes (4K DLAA) more so, and between
  the two sizes it depends on how the tiles fall into the title's two lists.
- Texel read-backs that meet a change of mapping (07, `VICTORY_REMAP_LAND_LATER`,
  on in the launcher) are held while the title is told the list ran, and land at
  the first later landing that finds the mapping lock free. Until then the title
  reads the water maps from before the change: about a frame for the usual short
  change, several to tens of frames in the long ones the switch was made for (150
  to 700 ms where the landing stalled), longer if changes follow each other. An
  allocation the change touches is dropped, not written. The other way is the
  frozen frame.
- Landing over memory the title was told it may use again (06): only with
  `VICTORY_EARLY_SIGNAL=1`, which is off in the code and in the launchers.
- What shaders left on the card (`lazy.rs`): a read of that memory by the kernel
  (the title writing a file straight from it) fails, and a change of protection by
  the title is not seen. Writes by the kernel land it first.
- What the title writes into a buffer picked by a computed index between two lists
  of one frame is seen a frame late (`draw/heap_buffers.rs`; whether the title
  does so is not known).
