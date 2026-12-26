# Mesh work in compute passes, built as an option (23/12, claude/geo-build)

**Corrected the same day ([clamps-ahead](findings-clamps-ahead-2026-12-23.md)): the arms below end a run at barriers
alone. The layer ended it at every draw that is not converted too, and in that form the option cost +1.9 ms of card
where this page says -0.95. [claude/runs-whole](findings-runs-whole-2026-12-23.md) keeps the draws that write nothing
inside the runs; it stays off until a game run.**

`VICTORY_MESH_COMPUTE=<hash>,<hash>,..`, off unset. Not run in the game. The replay measured the translator's programs
and the list cut. The replay runs neither `HostPipeline::new` nor the layer's recording: both were checked apart (below).

## What it does

A listed mesh program (the 32-lane fold, 128 vertices and 128 primitives, no store, group memory, derivative or id of
the draw, constant output rows, at most 60 outputs) is translated twice more: as a compute program that writes its
outputs to a buffer, and as a mesh program that reads them, or runs its own body where its group got no place
(`emit/shader/mesh_compute.rs`). Every other program is translated byte for byte as before: the 1,345 others of the
recorded frame compared (the option on against the translator before it).

In the layer a run of converted draws has its dispatches in a list of their own in front of its draws: the host list
is cut there (`Rec::cut`), and the compute list and the new list are sent after the first in the same call. The dispatch
reads the draw's own argument record (`ExecuteIndirect` of the dispatch signature); no root argument is set by the card.
A run ends at the next converted draw after anything but a state setting command or a converted draw was recorded, or a
barrier was asked for. A converted pipeline's draw that cannot be dispatched (a count, more than one record, a full
row of 1,023 draws, a barrier held, a full buffer) runs the program in its mesh stage. One buffer of 136 MiB
(`VICTORY_MESH_COMPUTE_CAP_MB` 128 of outputs) is made with the first converted pipeline; if it cannot be made the
pipelines are the plain ones. Nothing with the option off.

## Card, replay of `r1219b\capture-1` (ms a title frame, RTX 4070 SUPER)

The 14 programs, 12 loops, three processes, against the player's programs in the same process. The programs are this
translator's (`pass.py rtr`), the replay arm places the dispatches (`VICTORY_REPLAY_X`).

| arm | process 1 | 2 | 3 |
|---|---:|---:|---:|
| what the layer does: cut lists, clamps where the title has them (`meshcs+mccut`) | -0.95 | -0.90 | -0.95 |
| with the argument clamps moved in front, not built (`meshcs+mcmerge+mccut`) | -1.20 | -1.19 | -1.23 |

21.10 to 21.28 ms for the player's programs. The first two processes had something else at work (a column spread over
0.3 ms); the third was quiet. Splitting the lists itself cost nothing that could be read (step 0: -1.35 against -1.33
without the split, one process, busy).

Measured again after the review's corrections (below), three more processes: -1.04, -0.85, -0.86 ms (clamps moved:
-1.49, -1.14, -1.17), on 22.35, 21.77, 21.21 ms. Again the first two were busy and the third quiet.

The clamps are not moved because the compute list runs before every draw of its run: a clamp moved there could write a
scratch buffer an earlier draw of the run still reads. Worth 0.25 ms in the arm's form, nothing in the layer's; wants the runs whole first, then the batch buffers' reuse tracked against them.

## Textures written

Replay of `r1219b\capture-1`, the player's programs as the reference, the reference's own variation left out. The only
recorded frame that opens (`r1219` holds containers alone, `pawnshop` has no `frame.bin`).

A comparison of five runs (`frame.compare_outputs`) is not enough here: it read 0, 1, 2, 10 and 28 textures as
different. Over 8 runs the reference itself takes three forms of the 10. Over 20 runs a side, turn by turn:

| side | stable textures that ever differ from the reference | runs that differ |
|---|---|---|
| the player's programs again (control) | 1 | 1 of 20 |
| the option's programs, lists cut (`meshcs+mccut`) | the same 1 | 2 of 20 |

With the outputs' buffer forced to 8 MiB (most groups run the kept body), 12 runs: only that same texture, in 1.

The replay arm's buffer lacked 4 KiB of slack that the layer's has (a block's view starts up to 4,080 bytes further);
it has it now. It can only have mattered with a small buffer.

After the corrections, 12 runs a side, 526 textures, 446 stable in the reference: the control differs in 2 of them (in 1
run each), the option in the same 2 (in 2 runs each). The 8 MiB buffer was not repeated.

## The layer's recording, on the card without the title

A temporary test (kept outside Git) recorded through `State` with a mesh pipeline and a compute side of its own: direct
draws, indirect draws, a record of two (the mesh program's work), runs cut by a barrier and by argument clamps, and the
lists sent as `submit.rs` sends them. Debug layer and GPU validation silent; every draw read the values of its own
dispatch or ran its body. It found one fault, fixed: after a cut `list.list.cast()` is the last part, so a submission
sent that one twice and never the first (`Rec::head`).

Thread time of recording 980 mesh draws in 20 runs, the host list and its parts used again (3 runs each):
0.79, 0.84, 0.82 ms with the option, 0.19, 0.20, 0.17 without: **+0.6 ms a title frame**. The synthetic pipeline has one
root parameter; a title's has more, and only those that change are set twice. A list's first use makes the part lists:
4 to 6 ms once for 40 of them.

## The real pipeline path, and two faults a second reader found (corrected)

- With the option set, `HostPipeline::new` refused every pipeline of a listed program: it compared the translation's code
  with a buffer already moved out, so the mesh form that reads the outputs was made against a signature without its two
  views. Seen on the card before the fix: 28 of 28 pipelines refused. Now `Shader::mesh_forms` decides (the translation's
  own code, no code put in its place).
- After the fix, a temporary check (outside Git) made pipelines from the player's book by `HostPipeline::new`, debug layer
  on, no message: 14 of 14 listed programs, 28 of 28 pipelines with a compute side. Each drew twice with no groups
  through `State`: 56 of 56 dispatched, two part lists each time.
- A draw whose preparation recorded work behind its dispatch had its mark cleared with the draw's own, so the next
  converted draw could dispatch in front of that work. The mark now stays (`State::mesh_drawn`). Read in the code, not
  reproduced.
- The knob that ran one or two of the fold's four passes (`VICTORY_LAB_FORM`, for every mesh program) is out of the
  translator. With the option off all 1,359 programs of the recorded frame translate byte for byte as with the build
  before these corrections.

## Net

Card -0.95 ms (-0.86 in the quiet process after the corrections); +0.6 ms of list threads, at the project's weight of 0.05 ms a thread ms: about -0.9 ms.

## Not proven

- A draw of a title program with groups: the check above draws none.
- The game: the barriers around title work between runs, render targets after a cut, the preload of the compute
  pipelines, memory. One run, with the camera turning (hair, foliage, shadows; p50 and p95).
- Which list a player would use: `VICTORY_MESH_COMPUTE` takes program hashes and nothing in the tree carries them.
