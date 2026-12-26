# Graphics tables read by number: the card's side (23 December 2026)

Replay only, no game run. Recorded frame r1219b (two title frames), RTX 4070 SUPER, programs retranslated by this tree.
**The graphics programs that read a table's entry from an index buffer draw the same, draw by draw, and cost +0.31 ms of
the card** (+0.20, +0.31, +0.34; three starts). Under the stop rule of 0.4. Nothing of the processor side is in the layer.

## The translator chooses by stage

`set_index_tables(slot | INDEX_GRAPHICS_ONLY)`: pixel, vertex, geometry and mesh programs read the index; compute
programs are byte for byte as with no index buffer (all 799 of the frame; `index_tables_read_the_heap_index_from_the_index_buffer`
checks one). 554 of the 560 graphics programs differ (284 pixel, 186 mesh, 84 vertex); 6 read no table. Without the flag
(`VICTORY_NATIVE_DRAW`) every stage reads it, as before. `xlate` and `--retranslate` take the flag as bit 31 of
`--index-tables`.

## Exact, draw by draw from one input

`victory replay --compare --shaders <base> --shaders-b <graphics> --index-identity 999849 --diverge 2 --lists a..b --draws ""`
with `VICTORY_REPLAY_WALK=1` (new, [replay](replay.md)): the frame is walked in its own order, and at each draw whose
pipeline differs, what it may write is put aside and the draw alone runs with the first set, the second, and the first
again, from the same memory. Compared: its targets; for the 82 pixel programs with stores or atomics also every buffer
the frame changes and every texture in the unordered state.

| lists | draws | of which changed what they write | differ | unstable |
|---|---:|---:|---:|---:|
| 0..249 | 4,261 | 1,438 | 0 | 0 |
| 250..499 | 620 | 210 | 0 | 0 |
| 500..524 | 1,131 | 440 | 0 | 0 |
| 525..685, list 532 left out | 1,900 | 753 | 0 | 0 |

- **The check can fail:** the same walk with the second set pointed at a slot with no index buffer (every number 0) says
  `DIFFERS` five times in list 109 and stops.
- **Left out:** lists 524 and 532 (742 and 78 indirect executions, no direct draw). The walk has no merge of what the CPU
  wrote with what this run's shaders wrote, and the card is lost in them ("Runs that differ" in replay). List 524 loses it
  with today's programs alone; for 532 the two were not separated (`VICTORY_REPLAY_WALK_SKIP`).
- **Not shown:** the 5,071 draws that changed nothing they write compare nothing; an index that is not the identity (the
  processor side's numbers) is not in the replay at all.

## The card's price

Resident replay not used (`-e`, `-m`), one request a start, every view heap with the identity index, the set and a copy
of the base in the same request. Ms a title frame against the base:

| start | base | copy of the base | graphics read the index |
|---|---:|---:|---:|
| 1 | 20.81 | +0.03 | +0.31 |
| 2 | 20.91 | -0.06 | +0.20 |
| 3 | 20.80 | -0.01 | +0.34 |

Picture `eda64058` in every arm. (up-load read about +0.2 for the same programs chosen by hand.)

## Windows built in the program: not written

The exact form that saves 10.8 bench thread ms ([num-real](findings-num-real-2026-12-23.md)) gives a raw window a slot of
the recording's and a number like any other view. The program reads it as it reads every view: no translation, nothing
more on the card. The form with the window's place in the number is a further option (-3.2 bench thread ms, card price
not measured); it is not needed to pass either stop rule.

What would be built, once it pays (see the head of [num-real](findings-num-real-2026-12-23.md)): [the brief](brief-numbered-tables-2026-12-23.md).
