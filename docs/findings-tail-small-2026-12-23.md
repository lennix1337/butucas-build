# Two small cuts of the long frames (23 December 2026, claude/tail-small)

Items 2 and 3 of the order made from the live run of 23/12 ([page](findings-live-set-2026-12-23.md)). No game run: what
either change gives a frame is not measured. Tags: [code] read in the tree, [seen] in the run's logs or flight record,
[bench] timed here (9800X3D, RTX 4070 SUPER), [inf] inferred.

## Buffers the driver is asked for during play

**The 32 MB upload buffer is the pieces' upload memory** [inf, from code]. `pieces.rs` cuts the bytes of buffer objects from
a 32 MiB upload buffer (`UPLOAD`) and made a new one each time it filled, on the title thread that makes or fills the
object. It is the only 32 MiB upload buffer made on a title thread; the other one of that size (the mips' arena,
`texevents.rs`) is a fallback whose count did not move [seen]. The record did not keep who asked, so this is not read
from a line of it.

**Built, on:** a full buffer is kept and filled again (`VICTORY_PIECES_UPLOAD_KEPT=0`: as before).

- A buffer is filled again only when nothing holds it: each writer holds it while it writes, each queued copy until the
  submission it went ahead of has finished (the point its release already waited for) [code].
- Kept: 2 at most, 64 MiB beyond before. Under memory pressure none, and those kept go at the next submission.
- The same bytes: a fill whose title memory cannot be read still goes up, so what was not read is zeroed first, as in a
  buffer just made.
- Creations saved: not predicted. The record's upload creation times on the title thread mix these buffers with 8 MiB
  staging ones, which the change does not touch, and most short ones say no size. The minute's `pieces:` line now says
  `upload buffers made N, filled again M`.

In the run the driver took 5.1 to 25.0 ms a creation, 19 slow ones in the 23 s the live run's page counts; the whole log
names 36 slow ones on that thread, 5.1 to 36.8 ms [seen]. A buffer filled again costs no call.
`examples/driver_call_bench.rs` now times a 32 MiB creation, map and release together, beside its other calls; it was not run (the card's
line was held through every wait tried).

**The other two** have no caller in the record, and nothing was built for them.

- The ray tracing buffer of 37.7 ms was 2 MB [seen]. `rt/spare.rs` bounds its idle spares to 16 buffers and 32 MiB
  **in total**, and lets the longest idle go past that [code]. So a buffer of 2 MB can be made again because the bound
  let it go. In 14:16:33 to 45 the record's ray tracing buffers were made 14 to 38 times a second (27 to 79 MiB a
  second), beside 115 to 128 reuses [seen]. The count of made ones takes every caller, so the share that is spares
  missed is not known. **The bound: measure first.** The next run counts `rt.spares_new` and `rt.spares_over`.
- The shared buffer of 28.9 ms was under 1 MiB [seen]. It and the 37.7 ms one are not in the flight record, which was
  written before they ended (14:16:31 and 36) [seen].
- At the world's entry the record has creations on several list threads that begin and end together (five of 134 ms,
  three of 385 ms) [seen]: one stall in the driver that all wait for [inf]. Nothing ties the two above to it.

A slow driver call now says who asked: `CreateCommittedResource (a shared buffer) for 64 KB asked at list_scratch.rs:97`.

## The landing's gathering before the fetches

`relay_card_back` up to the fetch, with the run's counts (12,974 pieces compared and 380 fetched a frame, 10.5 landings)
on constructed inputs. The pieces that stay on the card are not counted in that build; some 820 a frame is from a
diagnostics log of 19/12.

| Part | Cost [bench] | A frame |
|---|---:|---:|
| Flags of 1,236 pieces and their union | 8 us a landing | 0.08 ms |
| Pieces left that stay (80 asked, up to 800 runs) | 1.5 to 11 us a landing | at most 0.11 ms |
| Pieces fetched because they were read (40) | 1 us a landing | 0.01 ms |
| Pieces that do not fit, short region (40) | 12 to 42 us a landing | 0.1 to 0.4 ms |
| Ordering what is fetched (38) | 0.5 us a landing | 0.005 ms |
| **Leaving a piece for the first time**, region of 128 MiB | **143 to 505 us a piece** (two builds) | by their number |

**What the first leave is made of** [bench]: `VirtualQuery` answers with the whole region from the address on, and walks
it to do so: 390 to 440 us at the start of a 128 MiB region, 30 to 50 us of 16 MiB, under 4 us of 1 MiB. The rest of a
leave: compare 1 us, three protections 2 us, the touch and the note under 0.3 us. At the world's entry many
pieces are left at once, each with its own query [inf].

**Built, on:** a region's answer is kept for the rest of the call (`lazy::Regions`, `VICTORY_LAZY_REGIONS=0`: a query a
piece), on the private path and on the views' path. A query answers from the address asked upward, so the answer serves
the pieces above it alone: the pieces are now asked in address order. Kept in the order they came, pieces coming
downward gained nothing [bench].

- The same answers as a query at the piece, while nothing changes. A change of a mapping drops what is kept
  (`watch::changes`): a plan through views takes that count before it looks, and `hold` compares it.
- Guards change protections without that count. The views' path asks the guards' book for each piece, and again in
  `hold` [code]. On the private path the time between a query and the protection is longer than before, as it starts at
  an earlier piece's query; the protection call checks the first page, as before [code].

| First leave, a piece, region of 128 MiB, pieces in address order | before | after |
|---|---:|---:|
| 100 pieces | 221 to 227 us | 15 to 22 us |
| 800 pieces | 143 to 148 us | 9 to 10 us |

**No frame figure follows from this.** A piece already left is skipped before any query, so only first leaves and unfit
pieces gain, and how many of them a frame has in the game is not known.

**In the run** [seen]: by second of the record from the world's appearance on, the relay's own time before the fetches
(the spans inside it left out) was 114, 177, 117, 76 and 100 ms, the longest 31.6 ms (29 of it on a processor). So it is
not the first 3 s alone.

**Not known.** That those long spans stood in this query is [inf]: the record has no stacks of the relay, and no log says
how large the regions of the title's heap are. After the entry the log says 1.1 to 2.5 ms a frame; the parts above
add to under 0.7 ms with short regions. What the rest is was not measured (cold memory, the copies' locks, longer
regions than constructed). The views' path was not timed. The minute a run is made, the line `which pieces to fetch`
in the first seconds is what says whether this cut is in it.

## Checks

`cargo clippy -p victory-gpu --all-targets --locked -- -D warnings`, `cargo xtask policy`, and the tests of `lazy`,
`land`, `pieces` and `freeze` in one thread (179 passed, 3 ignored). Run side by side with `land`, eight view tests of `lazy` fail,
the same with the switch off; a build of another branch without this change fails seven of them.
