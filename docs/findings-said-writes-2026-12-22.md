# What the title's CPU wrote, said instead of asked (22 December 2026)

No game run. Read from the code, the title's decompiler, the play log of 13/12, the diagnostics log of 14/12, the flight
records of 20/12 and the census of 3/12. Nothing here is measured in the game. The table of hook points, with addresses,
is in the title notes (`said-writes-hook-points.md`).

## What was found

- **Whether the heap feed reaches `Fed` is not recorded anywhere** (answered later the same day from 112 diagnostic runs: it never did; branch
  `claude/cpu-hooks`). Both logs say the seventeen hooks went in and neither
  holds the warning of a region going back to the old path. The line that says a region is fed is `info`, which the
  player's filter drops, and the records had no counter for it.
- **Much of what the feed names is the card's memory in the player's settings** (`VICTORY_NATIVE_R2=2`, `LAYOUT=wide`):
  the transient pool, and most of frame heaps 3 and 5 (the title's pool table in the logs of 19/12: heap 3 at 117.5 to
  147.5 MiB from R2's first byte against a mapped range from 118 to 169; heaps and ranges both lie 16 MiB later in
  today's code, read, not seen). The kernel is never asked about it, so statements save nothing there. It is now cut out
  of the regions. **What is left to spare is in frame heaps 1 and 2 (43.5 MiB)** and 0.5 MiB of heap 3.
- **The gpupool region would have cost more fed than asked.** The title's write-back job states the whole region every
  frame. As a fed region the first asking after it, once a frame, would have copied all of it. It is out of the feed.
- **One write of the draw items was stated by nobody:** the instance counts that the view's finish job adds to the
  argument records and counters, on the CPU path, after the item's build has written them back (the build's own write-back
  is heard already). A fed heap would have kept stale counts whenever the audit's sample missed them. The hook on the
  view's finish now states them.
- **The audit may refuse good regions.** A page found by one asking must have its statement by the next asking, and there
  are several askings a frame, while the flip states its bytes once, at the frame's end. Not changed: a looser rule would
  also hide a statement that comes after the list that needs it. The new line counts pages never named apart from pages
  named late, which decides it.

## What is now said in the player's log

Once a minute, "heap feed:": the kernel's askings a frame of that minute, those touching the heap's regions and the rest
(count, ms, MB), and per part of the heap, since the start, the stages, audit rounds, pages found, never named, named
late, 4 KiB parts found against named and pages answered from statements. The ms is for all regions together and counts a
touching asking whole: it is a ceiling, **not the share of one heap**. The flight records carry four `heapfeed.*` counters.

## The numbers

- Asking the write watch: 2.5 ms of the submit line in the mean (records of 20/12,
  [findings-cpu-chain](findings-cpu-chain-2026-12-22.md)). At 0.48 ms of frame a ms of the line (burn1, card held) all of
  it is 1.2 ms of frame.
- By class (census of 3/12, shares of a diagnostics run applied to a release run, before the card held R2): the 16 GiB
  reservation 0.86 ms, R0 0.54 (joined askings counted at their first address), the resource pool 0.27, R3 and R4 0.13,
  the page pool 0.07.
- **Frame heaps 1 and 2 are worth little** (inferred). They lie in R4 (74 to 117.5 MiB from R2's first byte, log of
  19/12), and the census has 0.13 ms of the line for R3 and R4 together. That is no strict ceiling: an asking is counted
  where it starts, so joined askings from R0 or R2 walk these pages under their own row. The other named rows (R2 0.93,
  reservation 0.86, R0 0.54, pool 0.27, page pool 0.07) make up the rest of the 2.82 ms. No new hook is due for the heaps.
- The two large costs outside them: the reservation (0.86, writers unknown) and R0's row, which is the joined askings that
  begin there, not R0 (findings, claude/watch-dead).
- No gain is claimed for this change. It is a correctness fix for the fed state and a count of whether the
  heaps reach it.

## The stale pass and "what to ask about"

Statements say which bytes were written. "What to ask about" (0.9 ms) works out which ranges the lists of a submission
read, so that they are refreshed; a write statement does not say that. The stale pass (0.8 ms, p99 9.2) merges the
title's bytes into copies that shaders in the air may write; its askings already go through the feed, and its merging
stands whoever names the pages. Neither is taken out.

## For the owner of the tree

`title.toml` has five new facts (`heapfeed.view.draws_at`, `draw_stride`, `draw_count_at`, `counters_at`,
`counter_stride`) and lost the two of the gpupool region. Its approved digest in `xtask/src/policy.rs` is not renewed here:
`cargo xtask policy` reports that one line until it is. A developer's `VICTORY_TITLE_DIR` without the five facts runs with
the heap feed not hooked.
