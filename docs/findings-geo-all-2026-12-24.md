# The converted programs picked by a rule, and what the turning frame holds (24/12, claude/geo-all)

`VICTORY_MESH_COMPUTE=auto` takes programs by a rule. **It does not replace the hand list**: of the 14 chosen by hand it
takes 12. **Off unset, as before. Card time of the turning frame was not measured**; written textures and buffers were
compared (replay, below). The 14 are still the only set with a measured gain, and that on the street frame. No game run.

## The rule

A mesh program is taken where the compute form accepts it (`Shader::mesh_refusal`) and it writes 24 or more output
scalars a vertex, position included (`MESH_RULE_OUTPUTS`).

- **Operations** (static, the 231 programs of the turning frame that accept the form): the compute form holds the same
  count of operations by name as the plain program, but for the output writes, the indices, the output count and the
  bookkeeping of the group's place. Operands and data flow were not compared, nor the mesh form that reads the buffer.
  None of 49,497 floating-point additions, subtractions, multiplications and divisions in the plain mesh programs
  carries a fast-math flag, so the driver may not fuse or reorder them differently in the two stages (inferred from the
  DXIL rules, not seen in the driver's code).
- The module's old note, "one of 40 outputs changes pixels in the replay", has no record found in the pages, the lab's
  logs or the history: the line came in with the unfinished commit 924f92c54. The texture comparisons on file (lab forms of the replay arm, the
  street frame, all 181 programs, `lab\empty-groups\tex.log` and `tex2.log`) read no difference. **Not reproduced, not
  explained.** The turning frame's comparison (below) reads no difference in its stable textures either.
- **Worth it: not shown on this frame.** The threshold comes from the street frame's census of 23/12, executions made
  direct, before the runs were built: the programs of 24 scalars or more gave -1.17 ms against -1.20 to -1.27 for the 14
  chosen by hand, and every program -0.55.
- The translator's forms under `auto` are byte for byte those it makes for the same programs named (157 of 157).

## The turning frame (`turn-card3-1120`, two title frames; counted from the capture and the translation, no card)

237 mesh programs; 231 accept the form (5 write no outputs or more than 60, 1 is not folded).

| set | programs | graphics pipelines | draws of the capture | of them colour passes | other depth (camera) | sun cascades |
|---|---:|---:|---:|---:|---:|---:|
| all mesh work | 237 | 349 | 14,480 | 8,892 | 1,170 | 4,418 |
| every program the form takes | 231 | 341 | 14,393 | 8,805 | 1,170 | 4,418 |
| `auto` | 157 | 217 | 7,955 | 7,955 | 0 | 0 |
| the 14 chosen by hand | 14 | 23 | 2,505 | 1,986 | 0 | 519 |

- The depth programs write 4, 8 or 10 scalars, so `auto` takes none of them. Two of the 14 are cascade programs of 10
  scalars and much arithmetic (6,839 and 7,499 instructions): `auto` leaves them out, and with them all 519 cascade draws
  the 14 convert. What they are worth alone was never timed (23/12: the dear depth programs gave -0.00 and -0.13). A rule
  that also took 10 scalars with much arithmetic (`auto` and four such programs: 161 programs, 609 cascade draws) waits
  for the same timing.
- **`auto` converts three times the draws of the 14.** The recording cost counted on 23/12 (some 0.7 thread ms a title
  frame for the 14) is per converted draw, so some 2 thread ms (inferred, not measured). It also gives 217 compute
  pipelines on this frame for 23; over the title's book of pipelines the count, the preload and the driver's memory are
  not measured.
- **The runs are cut otherwise.** 109 of the 157 take a texture, against 10 of the 14, and such a draw cuts the run first
  where a draw that stored into a texture stands in it (`draw/mesh_compute.rs`). So neither the 14's gain nor their
  recording cost scales by draws. Runs a title frame are not counted.
- **Translation:** a program the form or the rule leaves is translated once, a taken one three times (three programs are
  made). The 237 mesh programs through `xlate`: 0.1 s plain, 0.2 s with `auto` (three rounds each).

## Written textures and buffers (replay, one process an arm, `--images --raw`)

532 textures and 1,431 buffers. Two controls with nothing converted agree on 405 textures and 1,110 buffers.

| arm | programs | stable textures that differ | stable buffers that differ |
|---|---:|---:|---:|
| the 14 | 14 | 0 | 0 |
| `auto` | 157 | 0 | 1 |
| `auto` and four of 10 scalars | 161 | 0 | 1 |
| every program the form takes | 231 | 0 | 1 |

- The one buffer (not counting the layer's hashes of its pieces, which follow it) is a title buffer that differs by 1 to
  3 words: one and the same in `auto` and `all`, not in the arm between them, which holds every program of `auto`; another
  in that arm, not in `all`, which holds every program of it. So it is taken for timing noise that two controls did not
  show (inferred; more controls were not run).
- The 127 textures and 321 buffers that the controls write differently tell little: a fault in one of them can pass. Among
  them, two files with the 14 and two with `auto` are further from both controls than twice the controls' own distance
  (2 to 9 pieces of 4 KiB), none with `auto` and four or with every program: the same reading, and the same limit.
- That the converted arms ran the compute path is read in the code (`prepare` applies the replay arm before the images are
  taken); the logs of these runs say only the forms made (23, 217, 229, 341 pipelines).

## Can the depth pass's work be kept for the geometry pass or the cascades

No, as the frame is drawn:

- The programs of the depth passes (56) and of the colour passes (181) are two disjoint sets.
- No two of the 14,480 mesh draws have the same program and bindings, and no group of draws with the same title vertex
  views spans two kinds of pass.
- A cascade has another projection, so its positions are other numbers whatever is shared.

What would be left is one program computing what another program computes (a position from the same vertices): a merged
program of our own making, not a kept result. Not built.

## To finish

Time by pass of `ctl`, the 14, `auto`, `auto` and four, every program, `ctl` again. Ready outside Git
(`D:\VIctory-data\lab\geo-all\fix`: `card.py HHMM` takes one turn and reads `plan.txt`, one `ARM TAG stamps` a line;
`..\an.py` gives kinds, passes and programs from the stamps; the replay prints the runs as `blocks`). If `auto` does not
beat the 14, the rule gets a cost term for the two heavy cascade programs. Until that, `auto` stays off.

## The time on the turning frame: more programs cost more (24 December 2026, 16:40)

One process an arm, one hold of the card (99 s), stamps at every command, `turn-card3-1120`; ms of card a title frame:

| arm | programs | frame | compute | graphics | runs a title frame |
|---|---:|---:|---:|---:|---:|
| none | 0 | 25.58 | 13.11 | 10.11 | |
| the 14 | 14 | 26.01 | 15.91 | 7.62 | 40 |
| `auto` | 157 | 28.31 | 19.01 | 6.66 | 121 |
| `auto` and 4 of the cascades | 161 | 28.85 | 19.61 | 6.16 | 138 |
| all that take the form | 231 | 31.37 | 22.59 | 5.57 | 178 |

The arm is the plain one: no clamp is moved in front and a run ends at every barrier (40 runs a title frame for the 14, where the layer has 14 to 16 in the
game), so the absolute loss of the 14 here is the arm's; in the game they take 1.55 ms off the card with the multiply's proof
([page](findings-live-cuts-2026-12-24.md)). **Between the arms the answer is plain:** what `auto` adds to the 14 takes 1.0 ms off the graphics side and puts
3.1 on the compute side. The compute work of a program that is not dear in its mesh form is not paid back. **`auto` is not to be turned on; the 14 stay.**
The last control was disturbed (spread 14 ms) and is left out.
