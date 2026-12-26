# Said reads: a statement of the title's in place of compare and copy back (22 December 2026)

No game run, no card run. Records that already exist and the title's code through the decompiler. The table of hook
points with the addresses is outside the tree, with the title notes.

**Verdict: no hook of the title's pays for reads.** "The CPU reads this now" is already said, by the fault on a piece that
lazy landing left on the card, and it costs nothing when nobody reads. A hook on the title's lock calls would say less:
the title also reads through plain pointers. Its declared read-backs are small buffers (bytes to some tens of KiB) that it
fills with its own copies and reads by design.

## The old per-frame figures of some lines were five times high

The meter writes some lines every five seconds and divided their counts by the frames of its last one-second window:
`left on the card`, `copy-back census`, `put into title memory` and the other lines of that block whose counters are taken
there. Fixed here (they divide by the frames since the block last ran). Proof: in one run the census said 144 to 154 MB
fetched a frame where the line of the card's own counts, taken every window, said 29 to 30. Older records that quote
these lines are high by about five; the figures below are divided.

## Counts [log, flight record]

- With the player's lazy switches (diagnostics runs of 14/12): about 14 to 16 MB and 220 to 250 pieces a frame stay on
  the card with about no touches; 344 to 365 pieces (13.6 to 15 MB) of 10,400 to 10,900 compared are still fetched.
  What stays is pieces of the reserved pool, which the CPU never committed (`VICTORY_LAZY_POOL_RESERVED`); the one run
  without that switch leaves almost nothing through views.
- Part of what is still fetched is refused for good after one landing: nothing takes the mark away (`Held::touched`,
  `Held::read`). The same runs count 50 to 55 such pieces a frame on copies left through views (about 15 % of those
  fetched); private copies are not in that count. The one census by reason (13/12, without the reserved-pool switch, so
  not today's) has 6.4 MB of 29 MB a frame "read before", mapped and private, and 11.8 MB "unfit" (its 12 largest copies).
  A third to a half of today's remainder is inferred from the two, not measured.
- Who marked them is not identified. A fault of the title's marks, and so does a landing the layer asks for itself (a
  change of mapping, a kernel write, a merge through our view of the section); the census counted both as read or write
  faults. It now counts them apart and names each instruction or line of ours once.
- At world entry (runs of 19/12) landings burst to about 4 to 14 a frame for a period, then fall under 1.
- The player's flight records of 20/12 (five, windows overlapping) count no touch of a left piece.
- Compare and hash: about 500 dispatches a frame, 0.37 ms of card (518 commands in the replay).
- Relay's merge: 5 to 9 thread-ms a frame (2.2 to 3.2 ms wall).

## Priced and not built [predicted]

- **Leave a touched piece again after N frames without a fault** (the fault is still the proof): it removes at most the
  pieces refused for a touch, under half of the 14 MB, so 0.03 to 0.23 ms of p95 at most, nothing for a piece that is
  touched again, and each new touch holds every thread for a landing.
- **Take the mark away on the title's free or reuse statements** (the pager's and heap's hooks): the same pieces, the
  same ceiling.
- **Fetch nothing of what is still fetched:** 0.07 to 0.5 ms of p95 (5 to 9 thread-ms at 0.013 to 0.055), the upper end
  at the steepest slope only; 1.3 ms added to the relay gave -0.10.
- **Skip compares of pieces already left:** at most 0.04 ms of card. Where nobody reads, only a fault proves it (0.07 to
  0.18 ms were provable on 3/12).
- **Tell fences before landing the rest:** the title is not held by them.

## Open

Under today's switches, what the other half or more of the fetched pieces is refused for, and who lands the marked ones:
one diagnostics run with `VICTORY_LAND_CENSUS=1` says both. It is a question of lazy landing's own rules, not of a hook of
the title's.
