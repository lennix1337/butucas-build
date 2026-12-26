# The life of a light probe: our copy of the constants read them a frame early (claude/probe-life, 24 December 2026)

No game run. The recorded turning frame (`rec\turn-card3-1120`, rays on), its lists read from the capture, its buffers
dumped from replays, and a small model in place of the card. Scripts and dumps: outside Git
(`D:\VIctory-data\pc-game\probe-life`).

**The answer: it is ours, and it was not the probes' life.** A cell did not lose its probe early. The pass that ages the
cells got **the frame before's constants**, and the pass that makes the table got this frame's. When the grid had moved a
cell between the two, the ages lay under the old places and the table was read under the new ones: cells with a good probe
were read as having none and traced at once, past the title's ration.

## The fault

- [read, the recorded lists] The title copies its constants into a small buffer with a copy of its own list and binds them
  next. The layer turns such a binding into a "card fill": a copy from our host copy of that buffer into scratch, recorded in
  a list **in front of** the list that reads it (`host/place.rs`). That copy therefore ran before the title's copy, and the
  list's first dispatches read what stood there before. A list that came later in the frame read the new bytes.
- [data] The frame counter in the constants: the ageing pass had frame n, the table pass of the same frame n+1, the ageing
  pass of the next recorded frame n+1, its table pass n+2.
- [data] In both recorded title frames 14 bindings read 5 constant buffers this way, and the same 14 in the street frame
  (`rec\r1219b`): the two probe caches' reset and ageing passes (3), surface reconstruction, disocclusion and the temporal
  resolve (3), the decal arguments (1), the shadow tiles (2), the material masks and tiles and the light loop's preparation
  (5). It is every frame in both views. Whether the bytes of the other four buffers differ between two frames was not read,
  so what it did to the picture there is not known.
- The early read happens every frame; **the extra probes need more**: the probe grid must move between the two frames (the
  camera moves) with rays on. With a still camera the gain should be close to nothing (inferred; no still view was run).

## The proof by the model

The ageing pass is `new = max(old - 1, 0)` at the place the grid's shift gives, then the frame's marks write 64. With the
shift the card had, the model gives the card's buffer byte for byte (163,840 cells, frame 1; 9 cells differ in frame 2).

| | cells traced at once because "no probe" | of them, by the model |
|---|---:|---:|
| first frame, as recorded | 2,741 | 2,741, the same cells, one for one |
| second frame, as recorded | 1,639 | 1,812 (1,638 the same; the other 174 lie where a coarser level holds no probe) |
| first frame, model with the frame's own constants | | 361 |
| second frame, the same | | 151 |

With the copies moved behind the writes in the replay (`VICTORY_REPLAY_X=latefill`), the card's own counters:

| | cells listed | asked | traced at once, forced |
|---|---:|---:|---:|
| first frame, as recorded | 22,966 | 13,652 | 2,741 |
| first frame, copies behind the writes | 22,195 | 11,417 | 288 |
| second frame, as recorded | | 11,820 | 1,639 |
| second frame, copies behind the writes | 22,256 | 10,622 | 200 |

The groups of the two programs that shade what the probe rays hit, from the arguments the card wrote:

| groups | first frame | with the copies behind the writes | second frame | with |
|---|---:|---:|---:|---:|
| world cache (groups of 64) | 3,201 | 792 | 2,095 | 702 |
| second probe set (groups of 32) | 5,992 | 3,200 | 6,344 | 2,016 |

The title's budget is 256. As recorded, the forced cells used all of it up in every such frame, so no old probe was ever
renewed while the grid moved. With the mend the second frame (200 forced) has room for old ones again; the first (288) is
still over the budget and renews none: it starts from the ages and the table the faulty frames before it left, the second
from the mended first one.

Other dispatch counts in the same arguments buffer move too (first frame, second; which programs run on them and what they
cost was not read). Down: 5,592 to 2,912 and 6,136 to 1,672 groups; 5,482 to 576 and 3,278 to 512. **Up**: 27,176 to
28,584 and 26,440 to 28,496 (5 to 8%); 20,225 to 21,907 and 20,989 to 21,999 (5 to 8%). With the frame's own constants
other passes do different screen work, so the net card time is not known until the whole frame is timed.

## The mend

`host/card_order.rs`: the ranges the list's copies and shaders write on the card are kept (noted in `Shadow::gpu_writes`),
and a constant that lies in one of them is copied at the place of the read, by the list itself
(`HostList::fill_at_place`), not in front of it. The copies share a buffer of 128 KiB a list until it is full. The source
goes back to the state the list's writes left it in: common after a copy, unordered access after a shader's write. The
list's epoch is not moved, so the answers its ready caches hold stay. On by default, `VICTORY_CARD_FILL_ORDER=0` off. The
native r2 stats line says how many a frame are made so (about 14 expected, inferred; many more would mean that declared
shader ranges catch constants, each at the price of a barrier). One limit, as before this change: a shader's write does not
move the epoch either, so a constant asked again after one in the same list takes the earlier answer. Not changed: the card fills out of the card's own heap (`card_fill_at_based`), which a
shader of the same list could write too; none was seen in these frames (the lists' copies were looked for, shader writes
were not).

A capture made before this carries the fault: every card time read on `turn-card3-1120` holds the extra probes.
`VICTORY_REPLAY_X=latefill` takes them out ([replay](replay.md)). `r1219b` has the early reads too, but rays are off in it:
the world cache's shading runs no group there ([probes](findings-probes-2026-12-24.md)), so there is no such saving to
expect in it.

## What it saves

**Not measured in ms.** The timing run (`scripts/lab/frame.py`, this build, plain against `latefill`) did not get the
card: the PC was in use. By the group counts above, taking a program's cost as proportional to its groups (**inferred**):
with the live times of the two shading programs, 1.047 and 0.631 ms ([probes](findings-probes-2026-12-24.md)), some
1.1 ms; with their replay times, 1.118 and 0.852, some 1.3. So **1.1 to 1.3 ms of card for the two programs, in a turning
frame with rays**, before the probes' rays and the four small passes behind them (at most some 0.15 ms more for the passes;
the rays not sized), and less or more what the other counts above do. The layer itself adds a note of each declared shader
write and some 14 copies with their barriers a frame; that cost was not measured, and the replay cannot price it (`latefill`
moves copies with legacy barriers and notes nothing): it takes the switch off against on in the game. To settle the saving,
with the card free: `frame.py probe-life --frame <turning capture> --both exe=<this build> --b VICTORY_REPLAY_X=latefill`,
whole frame and every pass, and the written textures (`--outputs`).

## Not verified

The mend has not run in the game. The replay shows the effect of the order (by moving the recorded copies), not the layer's
own code. A device test covers that (`a_constant_the_list_copied_is_read_after_the_copy`). An earlier form of the mend and
of the test passed on the card with the debug layer, and failed with the switch off. **The present code is not compiled and
its test not run** (the PC was in use): the shared buffer, the source's state, the epoch left alone, the test's shader
case. No clippy, no `cargo xtask policy`. The picture was not looked at.
