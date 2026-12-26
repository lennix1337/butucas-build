# Fewer commands: runs of executions as one (22 December 2026, claude/shape-merge)

(The replay arms and the census named here are on branch `claude/shape-merge`, not in this tree. A second reader repeated the decisive arm on 22/12: 0.29 ms,
and holds the verdict; its "0.03" at the low end came from a pair that did not run the frame's work, so read "at most about 0.3".)

RTX 4070 SUPER, the recorded street frame of 19/12 (`r1219b` capture-1, two title frames), the player's programs,
`aliascast`. Replay arms, one census and one probe. No game run. Nothing built.

**Verdict: closed.** One command in place of each run of mesh executions is worth 0.03 to 0.3 ms of card in its ideal
form, before the cost of anything that would have to make it.

## The frame (a title frame)

| executions of one record | all | run nothing (`argsf.txt`) |
|---|---|---|
| mesh | 3,513 | 1,147 |
| compute | 1,287 | 1,040 |
| indexed draw | 328 | 151 |
| draw | 269 | 190 |

Mesh runs (`--ei-census`: one pipeline, signature and fixed state, no barrier or work between; root constants, root views
and tables may differ; every table is in one heap): 885 runs for 3,513 executions. 466 singles, 116 runs of 2, 144 of 3
to 4, 71 of 5 to 8, 88 longer. Compute runs save 130 commands, the draws 250.

## What a command costs here

| arm (`VICTORY_REPLAY_X`) | ms against the frame |
|---|---|
| `einull`: every execution reads zeros | -11.0 |
| `noind`: every execution left out | -11.5 |
| `eitiny`: every execution one group, direct | -5.4 |

An empty indirect command is 94 ns (`einull` less `noind`, 5,398 of them). The 1.1 to 1.4 us "a command" of
`eitiny` less `noind` (tried.md, the floor of the command stream) holds the one group's own work and, for compute, its
drain: it is not what merging takes away.

## The ceiling of one command a run

The arms make the runs' draws direct, with the first one's state held for the whole run, so both sides run the same groups;
the only difference is the number of commands (6,094 against 837 in the two frames). The picture is not the title's.

| pair | ms saved by one command a run |
|---|---|
| one group a draw: `msame` against `mone` | 0.24, 0.30 |
| each draw's own count of groups, as 1 x G x 1: `gsame` against `gone` | 0.03, 0.12 |

`gown` (the runs' draws direct with their own counts and state, the picture the same): -0.19. That is reading the arguments
from card memory, which a merged command still does.

Probe `tools\shape-merge-probe` (4,096 draws with 16 constants and a table set for each, 1 to 16 groups of 128 vertices):
K draws as one amplification dispatch or as one indirect execution of K records with a constant a record take the same
time as each other, 57 ns a draw less than K commands at one group, 120 at four, some 330 at sixteen. The frame's own
pipelines do not show the larger figures.

## Executions that run nothing

| arm | ms | picture |
|---|---|---|
| `zall`: all 2,528 left out, their barriers kept | -0.35, -0.50 | same |
| `zdisp`: compute alone | -0.26 | same |
| `zmesh`, `zdraw` | -0.06 each | same |

Nothing of this is reachable as it stands. A recorded command cannot be taken out by the card. A count buffer makes a
compute execution 1,260 ns against 40 (`tools\ei-merge-probe`), so gating 1,040 dispatches that way costs more than the 0.26
it could save. A count of zero is known only when the card has written it. Predication was not measured: it adds a command
of its own a dispatch and needs a pass of ours to write the predicate (three counts do not fit one 64-bit test).

## What the merged form would have taken

An amplification shader per mesh pipeline, mesh and pixel programs translated to read their root constants and root views
by a draw index from a payload, the tables as heap indices, the layer holding back a run's state and writing its records,
primitive order kept. For 0.03 to 0.3 ms, less the amplification stage's own cost in real pipelines: not built. Vertex
pulling for the plain draws would take 250 commands, some 0.02 ms: not built.
