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

- Landing over memory the title was told it may use again (06, `EARLY_SIGNAL`).
- Legacy `scripts/play-foxhound.ps1` still sets retired switches nothing reads:
  `VICTORY_UNDER_PARTS`, `VICTORY_RTV_STRIDE_112` (not set by `Play-VIctory.cmd`,
  `apps/victory/play-defaults.txt`, or `launcher-native`).
- `fg.rs::present_end` sleeps (`r.sl.reflex_sleep`) while holding `r.control`
  on the presenting thread (09, confirmed at `crates/victory-gpu/src/fg.rs`).
- The asset policy names shader identities in the tree as a fault: they exist in
  `draw.rs`, `streamline.rs`, `pipeline/make.rs`, `emit/mod.rs` and the launcher
  (08, 09). Known, not cleaned up.
- `VICTORY_PREP_WORKERS` above 1 prepares nothing in parallel (05).
