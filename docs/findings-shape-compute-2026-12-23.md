# The shape of the compute chain (23 December 2026, claude/shape-compute)

**A second reader (23/12):** closed holds (-0.28 and -0.35 ms, not exact). But the arm also rewrites barriers: its own base differs from the player's frame in 105 of 526 written textures, and it
drops barriers that publish indirect arguments and copies, so "2.4 ms with no wait at all" is no ceiling. The arms are on the branch `claude/shape-compute`.

RTX 4070 SUPER, the recorded street frame of 19/12 (`r1219b` capture-1, two title frames), the player's programs,
`aliascast`. Replay arms, two probes and a dependency census. No game run. Nothing built.

**Verdict: closed.** Leaving every wait between compute commands out is worth 2.4 to 2.6 ms of card, with a wrong
picture. What a census of dependencies lets go is 0.3 to 0.46 ms, and the schedule built from it is not exact yet.

## The frame (a title frame)

- 3,192 dispatches, 2,152 with groups, 813 pipelines. 1,288 indirect, of which 1,040 run no group.
- 571 waits between two runs of compute work; 517 of the 718 runs hold one work.
- By static reach (which root views and heap slots each translated program touches, with the frame's descriptors),
  169 waits can go with the recorded order kept, 155 when a read through an index loaded from memory (616 dispatches)
  is ordered against every write.
- With reordering, a model on each dispatch's own time: recorded levels 8.74 ms, as soon as dependencies allow 8.14,
  placed by time 7.95, each work started when its own inputs are done 7.39.

## Arms, ms of card a title frame against the recorded order through the same code path

`VICTORY_REPLAY_X=sched=<file>` puts a run in the order and with the waits the file names.

| arm | what it is | ms | screen |
|---|---|---|---|
| `csfree` | no wait between two compute commands | -2.43, -2.52, -2.59 | wrong |
| recorded order, waits without a dependency out (three graphs) | reachable form | -0.39, -0.40, -0.35 | same |
| reordered, loose and strict graph | | -0.29 to -0.43, -0.20 to -0.39 | same |
| reordered, placed by the dispatches' own times | | -0.46 | same |
| reordered, dependencies ignored between same shape consumers (bound of fusing) | | -0.39 (loose in that run -0.31) | same |
| reordered, dependencies ignored between dispatches of one program (bound of one dispatch over ranges) | | -0.33 (loose -0.31) | same |
| `samepso`: no wait between two dispatches of one pipeline | bound of one dispatch over ranges | -0.10, +0.03 | wrong |

The second row is one request with three processes a side; the others are one request each.

## Which forms

- **Waits with no dependency:** the 0.35 to 0.4 ms above. One removed wait is about the 0.95 us drain of
  [cs-tail](findings-cs-tail-2026-12-22.md).
- **Neighbours side by side:** reordering adds at most 0.1 ms to that.
- **One program over ranges as one dispatch, fusing by the translator:** nothing beyond removing the waits.
- **Indirect dispatches that run nothing:** 0.26 ms if all were gone, and no cheap way to take a recorded one out
  ([shape-merge](findings-shape-merge-2026-12-22.md)).
- **Split barriers** (probe `tools\cs-split-probe`): an enhanced or a transition barrier split round other work times
  the same as the whole one. A wait for one producer alone cannot be said on one queue: by hand the probe's three
  dispatches take 11.6 us, with every form D3D12 offers 19.4.
- **Compute beside graphics on the direct queue** (probe `tools\cs-overlap-probe`): draws then chain takes the sum of
  the two, with waits scoped compute to compute as well. That front is the second queue's.

## The schedule is not exact

Every texture the frame's shaders write, byte for byte, three runs of the recorded order against two of each schedule:
the screen is the same, but 23 textures differ beyond their own variation with the loose and with the strict graph
alike. Against a control that adds waits (`solo`), 8 textures that never vary under the recorded order or the control
differ with the loose schedule: 640x360 targets of one pass chain. So the census misses a dependency. Not found which:
placed resources that share memory are not in the graph, and a program's reach may have a hole. A graph with more
dependencies lets fewer waits go, so 0.46 ms stays the upper bound.

## What it would take live

A table of reach per program from the translator; the reach of each of some 3,200 dispatches a frame worked out on the
list threads from the descriptors, looked at again at the submission; the title's waits rewritten from that; counts of
indirect dispatches taken as unknown. A wrong entry is a silent wrong picture, and the offline census is wrong already.
The processor pays for it (some microseconds a dispatch, not measured). For at most 0.4 ms of card: not built.

Tools, outside the tree: `lab\shape-compute` (`dag.py` and `dxa.py` the graph, `sched.py` the schedules, `texsched.py`
the textures); `replay <capture> --dag` writes the frame as text for them.
