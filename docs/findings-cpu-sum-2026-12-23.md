# The processor: eight fronts and four more, added up (23 December 2026)

No game run: benches, probes, records and logs of 19 and 20/12, the title's code. Thread ms a frame of 32.6 ms. Each front was read again by
a second reader, who lowered most figures; the ones here are after that. All eight are in the set, the four of the second leg are not.

| Group | 19/12 | with the set | What was cut |
|---|---:|---:|---|
| The title's threads | 137 | 135 | its views keep their shapes a thread (1.3, bench); the heap feed's hooks, which never fed, only when asked for (0.5) |
| Six list threads | 102 | 90 to 94 | descriptors of a draw's own constants made from the record (4.5 in the bench, some 7 at the game's counts, inferred); no shared counter, reference or repeated question a draw (2); ray tracing's temporary buffers used again (1.2 to 2.8, inferred) |
| The driver compiling behind | 38 | ? | not seen in any session after the store was mended on 19/12: may be gone |
| Landing and relay | 23 | 22 | a page not there faults once, not three times |
| The line and its pool | 22 | 22 | nothing; the pool's jobs are now named by who asks |
| Views, records, aside, heap-sync | 11 | 8 to 9 | a heap slot stays where nothing it was found from changed; a small round begins alone |
| Streaming, audio, send, others | 23 | 23 | XMA reads a frame where it lies (no figure) |
| **All** | **356** | **338 to 344** | **12 to 18 of the some 120 that have to go** |

By the slopes measured on 19/12 that is 0.1 to 0.4 ms of p50 and 0.8 to 1.3 of p95: less than one run can show.

**Mended on the way:** a dword the card wrote could stay out of title memory for good when the title already held its value and the card changed it again
(`safecopy::merge_newer`, on for the player); a page that came back while a landing waited took the card's bytes over newer ones of the title
(`land.rs`).

## Why it does not add up to 120

- The title was made for 30 frames a second on its console, where the card reads the title's records and memory in place. We ask 60 and do for each frame what the
  console never did: translate, look up, compare, copy back.
- The title already sends only what changed. Where its code was read, there was nothing it knew and we threw away, but for its job pools (some 90 ms), which
  nobody has named yet.
- Exact small cuts are used up at 1 to 5 ms each. **One form is known with tens of ms: the card reads which descriptor a record of the title means, by its number.** Its
  price read +1.46 ms of card on 22/12 ([shape-cpu](findings-shape-cpu-2026-12-22.md)) and was taken apart since ([up-load](findings-up-load-2026-12-23.md)): +0.78 for every program,
  about +0.2 for graphics alone, not shown exact. The 18 to 22 thread ms once named for graphics alone are not shown: the form that is exact today
  saves 1 bench thread ms ([lists](findings-num-lists-2026-12-23.md)), the large figures are bare loops ([filler](findings-num-filler-2026-12-23.md), [hazard](findings-num-hazard-2026-12-23.md)). Inside the real function ([num-real](findings-num-real-2026-12-23.md)) it saves
  5 to 9.5 thread ms for +0.31 ms of card: about even, put aside.
- What a draw costs when nothing changed ([up-draw](findings-up-draw-2026-12-23.md)): no draw of the recorded frame comes with nothing new, and its price in the game was not sampled: measure first.
- The tail ([up-tail](findings-up-tail-2026-12-23.md)): a decoration bake whose slots do not move no longer stands for the card; one with new textures no longer either ([bake-new](findings-bake-new-2026-12-23.md)).
- The records the title's stores name ([up-records](findings-up-records-2026-12-23.md)): 0.1 to 0.2 thread ms on a calm PC, 0.9 beside other work; off until a run shows no writer is missed.

## What only a run can tell (one of a few minutes, asked of the owner)

**Run on 23/12, cut short: what it answered is in [live-set](findings-live-set-2026-12-23.md).**

The set has never run. The thread line of the A/B log gives the real sum; `D3D Background Thread` in it, whether the driver still compiles; `line.stand_lists_ready_prefix_us`
in the flight record, whether sending ready lists early is worth its size (model: 2 to 3.4 ms of the line at p95); the pool's spans by caller, whose work its 10 ms are;
`VICTORY_SUBMIT_GATHER_FLIGHT=1`, what the line stands for while it gathers (up to 3.8 ms at p95); `VICTORY_DSTORAGE_STATS=1`, streaming by part; and with
`VICTORY_PORT_DESCRIPTORS=1`, `_EVERY=1`, `_CHECK=100000`, whether every record's writer is told of.

Added since: `bake.sent_behind` against `bake.waited`, `bake.settled` and `bake.lists_full` in the `flight:` line, how many of the stands of 5 to 40 ms at bakes are gone (and the faces, looked at);
`VICTORY_JOB_TIMES=1` with the notes' own title folder ([jobs-pools](findings-jobs-pools-2026-12-23.md)), the names and times of the title's jobs, some 90 thread ms; a stack sample of the list threads and
recorders, what a draw costs outside its tables ([up-draw](findings-up-draw-2026-12-23.md)) and what our 6 ms on the recorders are ([jobs-recorders](findings-jobs-recorders-2026-12-23.md));
`E-GPU-PIPELINE-MANY-RECORDED`, whether a session gets to 2,000 pipelines (not the driver's limit, which is in bytes: [late game](findings-late-game-2026-12-23.md)). Two runs at most: the set as the player has it, with the counters that cost nothing; then the one that asks.

## The pages

[tables](findings-cpu-tables-2026-12-22.md), [the rest of a list](findings-cpu-lists-rest-2026-12-22.md), [landing](findings-cpu-landing-2026-12-22.md),
[line](findings-cpu-line-2026-12-22.md), [crowd](findings-cpu-crowd-2026-12-22.md), [hooks](findings-cpu-hooks-2026-12-22.md), [the title's threads](findings-cpu-title-2026-12-22.md),
[the chain](findings-cpu-chain-2026-12-22.md); second leg: [records said by the title](findings-next-said-records-2026-12-23.md), [windows](findings-next-windows-2026-12-23.md),
[only what changed](findings-next-clean-slots-2026-12-23.md), [bytes](findings-next-bytes-2026-12-23.md).
