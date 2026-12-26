# Three openings on the 24th: who holds the long frames, and where the card's time goes

The camera turned in all of them (draws swing by 1,630 to 1,650 at 2.14 s), on the save of 19/12, with the player's settings: Series X, rays on,
DLSS performance, Reflex off, no generated frames, 5 s to settle and 15 s measured. The run of 23/12 had not turned; its 29.7 / 39.7 ms are of a
still view and compare with none of these.

| | p50 | p95 | p99 | max | frames |
|---|---:|---:|---:|---:|---:|
| 19/12, the last turning run of that evening (25 s) | 27.3 | 37.3 | | | |
| Opening one: the set of 24/12 (73728540c), with the names of waits and jobs on | **26.3** | **35.4** | 44.3 | 57.5 | 565 |
| the same frames, when the card was done with each | 25.7 | 29.6 | 35.4 | | 564 |
| Opening two: stamps on 4 frames of every 40 (they cost some 2.3 ms each) | 27.2 | 38.5 | 43.4 | 60.3 | 538 |

One run against one run: a direction, not a proof. The picture of opening one was looked at and is right. The geometry by compute and the
multiply without its guard were off in all three.

## Who holds the long frames (opening one; 20 of 564 over 38 ms)

- **Our guard on the title's descriptor heap.** 229 write faults and 22.4 thread ms a frame, of them 94 faults and 16.8 thread ms on that one
  heap (54 MiB). Several of the title's recorders write one block at once: one opens it, the others wait for its claim (`watch/ring_soft.rs`).
- **Our reading of the same heap beside the line** (`beside: the heap's views`) is the longest wait in 10 of the 20, off a processor most of
  the time.
- Then a list translated in 20 ms and more (3), a request of the streaming (2), one buffer for ray tracing made in 30 ms (1).

The faults on the tables' ring are taken out in `claude/heap-guard`, not run in the game; the records in front of the ring and the
standing on other guarded pages stay ([page](findings-heap-guard-2026-12-24.md)).

## Where the card's time goes (opening two; 28 whole frames)

**Corrected the same day:** the frames of this table were cut by the title's frame count, which put two frames' work in some and
raised the mean. Cut at the card's own frame the same file gives 25.54 ms busy, not 30.0, and probe atlases 2.12, not 2.75
([slow-card-frames](findings-slow-card-frames-2026-12-24.md)).

30.0 ms busy with the stamps' cost in it, 3.0 ms in holes between lists (the holes hold each list's resolve of its stamps: a ceiling, [one-list](findings-one-list-2026-12-24.md)). Against the recorded street frame (still, no rays, no DLSS; 20.3):

| | live | replay |
|---|---:|---:|
| depth and geometry buffer | 6.2 | 5.8 |
| **indirect light: probe atlases and irradiance** | **2.75** | 0.47 |
| DLSS | 1.6 | none |
| copies, the title's and ours | 1.6 | 1.1 |
| sun shadows: cascades 1 to 3 and the mask | 2.7 | 1.4 |
| ray tracing: traces, builds, updates, top levels, inputs, copies | 1.3 | 0.1 |
| our compares and argument clamps | 1.5 | 0.8 |

So the "4 ms with no name" of 23/12 are mostly the indirect light and the shadows of this view, not one hidden thing.

## The recorded frame

Opening three recorded two title frames of the turning view with rays (2,297 bottom levels, 6 top levels, the queues and their waits). What of
it can be trusted is being proven (`claude/turn-proof`); the fronts on it are `probes`, `title-queues-2`, `ours-live`.
