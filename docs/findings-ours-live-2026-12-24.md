# Our own card work in the turning view: what is asked for by something that did not change (claude/ours-live, 24 December 2026)

RTX 4070 SUPER. The recorded turning frame with rays (two title frames), replay only, no game run. The recorder turns
`VICTORY_ALIAS_CAST` off, so every arm here adds `VICTORY_REPLAY_X=aliascast`: without it the frame reads **0.39 ms
higher** than what the player pays (three starts). Times are ms of card a title frame.

## Built: the open clamp batch stays behind a straight execution

`VICTORY_INDIRECT_BATCH_KEEP` (on; `0` is the form before). An execution that reads the title's record where it lies
under the title's own wait (`VICTORY_CLAMP_PROVED`, on for the player) ended the open batch of argument clamps, so the
next clamped execution recorded a pass of its own: a global wait for shader writes, a change of state of the scratch
buffer, a dispatch and another change, in the middle of a run of draws. Such an execution writes nothing and records
nothing of ours. Every other thing that ends a batch still does (a draw that stores to buffers, a copy into title memory,
a dispatch at the title's next wait or draw).

The replay cannot run the layer's recording, so it says the same of the recorded lists (`VICTORY_REPLAY_X=clampupdrop`,
`replay/play/clamp_up.rs`): 87 passes of two title frames go behind the pass before them.

The clamp arms run the capture's own programs, which the player's translator made (no `--shaders`).

| against the frame as recorded (with `aliascast`), eight starts, no stamp a command | ms of card |
|---|---:|
| the passes gone, with the wait each recorded for itself | **-1.05** (-1.13 to -1.01) |
| the passes gone, that wait left in (the low bound) | -0.35 (-0.40 to -0.33) |

So the gain in replay is **0.35 to 1.05 ms**, and it is not known live. With a stamp a command (three starts) the arm with
the wait gone reads the frame's sum at 23.34 against 24.36: indirect mesh draws 6.32 against 7.02, barriers 0.30 against
0.46, the clamps themselves 0.39 against 0.53. So most of the cost is not the dispatch: it is what the wait and the two
state changes do to the mesh draws around them.

Which of the two bounds the layer gets rests on whose wait stands at a moved pass. A frame does not say it, as the layer
joins the title's global wait into the clamp's own. Counted in the capture: of 16,295 pairs of consecutive draws that
write no buffer, with no clamp and no other work between, 8 have a global UAV barrier between them. So the title rarely
waits there, and the wait at a moved pass is very likely the clamp's own (inferred).

**What says it is exact.**
- The reasoning: a later execution of the batch reads what it read before. The pass runs where the batch was opened, and
  every writer of title memory that ended a batch still does.
- The replay arm writes what the frame as recorded writes: 532 textures, none different beyond what the frame does by
  itself (`frame.py`'s comparison: three runs of the frame, two of the arm, two controls; `clampup: 87` in the same
  executable). 127 of the textures vary by themselves, and a change inside one of those can pass unseen. Buffers were not
  compared. The same comparison found the fault of the arm's first form (below).
- The layer's own code, a temporary test through `State` (outside Git, the software adapter, debug layer silent): a
  batched record, a straight one under a proved note, a second batched record. With the change the third joins the first
  pass, with `=0` it records a pass of its own, and every execution runs its own record. The three batch tests of the tree
  pass on the card.

**What none of this covers.** The replay plays recorded lists: the layer's change has not run on a frame of the title, in a
replay or in the game. How many passes it saves live is not measured (`VICTORY_INDIRECT_PATH_CENSUS=1`, the line "indirect
batch cumulative recording receipts", `tables`, with `=0` against unset), and distant shadows and geometry are to be looked
at in that run.

A first form of the replay arm moved any number of passes behind one, and five textures differed (the distant shadow
atlas and what is made from it), with and without the wait. The list's scratch has eight places used in turn, and a moved
pass wrote over a place that draws before its old position read. Said again over the listing, without the card: all 7,670
executions read the place of the latest pass, so the model of the places holds; the first form has 26 such moved passes,
all in the two lists that draw the atlas; the arm as it is now (at most six behind one, 87 moved) has none. The layer
takes no further place (its jobs go into the open batch's own), so it has no such limit.

**Passes still opened behind draws that write nothing, with no straight execution behind them: 14 a title frame.** In 7 of
them the pass before had all its 256 jobs taken (counted in the capture), and in 1 the record's buffer was none of the four
it could read. Why the other 6 opened is not in the recording (one candidate, not verified: the layer's `stores` flag comes
from the console's code, which a capture does not carry, and is true where that code is not all known). A wider job table
would take the 7: not built, not measured.

## Each of our kinds of work, and what would prove it unneeded

The frame's work of ours with stamps (the stamps' own cost in it), and the commands a title frame:

| kind | ms | commands | unneeded, and the number | verdict |
|---|---:|---:|---|---|
| compare of card copies | 0.60 | 492 | of the compare results that last to the frame's end, 1,234 of 2,137 whole pieces and 8,541 of 9,300 pieces by mark read the same as before | not exact to skip: the processor does not know which at record time |
| argument clamps | 0.53 | 132 | 46 passes opened after a straight execution closed the batch, with no writer between (43 moved by the arm) | built |
| copies of textures, card to card (title's and alias) | 0.37 | 100 | 44 of 96 alias copies have no read through a table before the next write | not proven: a read by a number from memory is not seen |
| copies of buffers, card to card | 0.15 | 642 | not looked at again ([our-card](findings-our-card-2026-12-22.md): under 0.07) | left |
| changed bytes sent up | 0.14 | 525 | they changed | needed |
| ray tracing bottom-level builds | 0.35 | 4.5 | other places and counts in the second frame: new geometry | needed |
| top levels | 0.16 | 5 | five places a frame (3,574, 1,305, 1, 1, 1 instances); the first two of the one-instance builds get byte-identical instance descriptions in both title frames, so one is built twice | left: see below |
| updates | 0.06 | 10.5 | whether their vertices changed was not read | under 0.1 |
| passes over the builds' inputs, structure copies | 0.08 | 109 | | under 0.1 |

- **The top level built twice.** The instance buffers were dumped after the frame and compared: the third and fourth build
  of each title frame have the same 64 bytes (and the same flags), the fifth differs. One build of one instance has no time
  of its own in the stamps (the five read 0.16 ms together, all on the first's stamp). The two stand at two addresses, so a
  cut would copy in place of building. Not built: nothing to gain that can be measured.
- **Clamps of arguments the title's culling already bounds:** not looked at. It needs what the programs that write the
  records can put there. What is skipped today is what `VICTORY_CLAMP_PROVED` reads straight.
- **The compare.** All compares and hashes left out: -0.66 to -0.70 ms (not exact, the ceiling). 9,585 pieces a title
  frame are compared by the programs' marks and 2,526 whole. The whole ones are of programs with no mark (one 37.7 MB
  buffer is compared whole each frame: 28 of its 576 pieces differ). The exact cut is marks in more programs: the
  translator's work, its ceiling is the compare's 0.6 ms, and what the whole pieces alone cost is not measured.
- **The holes between lists** (live, `card2-1116`, 28 frames): 3.00 ms, of which 1.47 between submissions (48 gaps, 50
  submissions a frame), 1.29 between lists of one submission (154 gaps) and 0.24 from the frame's last list to the next
  frame's first. The replay has 0.77. Of the recorded frame's 335 lists a title frame 116 hold barriers only and 55
  nothing. Nothing here is work of ours on the card; fewer host lists is the recorder's work and was not measured.

## The two cuts built before, on this frame

Eight starts an arm. The programs were translated again from the capture's containers in both arms, with
`VICTORY_USER_ZERO=0`, as `--retranslate` refuses 1. **The player runs `VICTORY_USER_ZERO=1`**, so these are figures of
programs the player does not run.

| against the same programs without | stamps off | with a stamp a command |
|---|---:|---:|
| `VICTORY_LEGACY_MUL_PROVEN=1` | **-0.36** (-0.44 to -0.29) | -0.38 (-0.47 to -0.31) |
| `VICTORY_MESH_COMPUTE` (the 14 programs, the rule of run-ends) | **+0.10** (+0.06 to +0.13) | +0.19 (+0.11 to +0.24) |
| both | not run | -0.07 (-0.11 to -0.02) |

**The geometry by compute loses on this frame**, where the street frame read -1.08 to -1.24: its runs here are 81 in two
title frames (26 there), 75 of them ended by a barrier. It should not be turned on by the street frame's number.

## How it was run

Sets, scripts and stamps, outside Git: `D:\VIctory-data\lab\ours-live` (`arms4.sh` the clamp arms and the instance buffers,
`arms.sh` and `arms3.sh` the two earlier cuts with and without stamps, `outputs_once.py` the written textures,
`gates-card.sh` the device tests). All arms of a
start in one process (`VICTORY_REPLAY_SETS`), in one turn of the card.
