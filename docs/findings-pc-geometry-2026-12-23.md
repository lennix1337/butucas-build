# Geometry as a PC draws it: vertex program and index buffer against the mesh forms (23/12, claude/pc-geometry)

**Corrected by the second reader (23/12); where the text below says more, this holds.** "Exact" rests on the textures of one recorded capture: 9 of the 14 programs read a first lane's value where the
vertex form takes the lane's own, which is not proven. The indirect classic form drops a draw when its index buffer is full; the form being built does not. The gap to that form is 0.12 to 0.15 ms, near
the noise (the player's programs against themselves read -0.11): "does not beat it" holds, "loses" is not shown. "Depth and shadow" means the two dear depth programs, 522 of 2,952 depth-only draws. The
arms live on `claude/pc-geometry` (they need lab forms in the translator that the set does not carry); the same for the empty groups on `claude/empty-groups`.

Replay only, frame `rec\r1219b\capture-1` (two title frames), RTX 4070 SUPER. Arms built, nothing of the layer changed,
no game run. Times are ms of card a title frame; three process starts an arm, ten loops; arms compared were timed in one turn (the columns below are different turns).
14 mesh programs (the dear ones), 24 pipelines, 1,968 draws a capture.

## Verdict

The classic form is exact and does not beat the thin mesh form once the executions stay indirect. Do not build it in place
of claude/geo-build.

## Times, against the player's mesh programs

| form | executions made direct | title's executions indirect |
|---|---:|---:|
| thin mesh program, compute does the group's work | -1.46 (clamps moved) | -1.22; -1.46 clamps moved |
| vertex program + index buffer from a compute pass | -1.64; -1.68 clamps moved | -1.24; -1.32 clamps moved |
| compute writes vertices and indices, a small vertex program pulls them (clamps moved) | -0.24 | not built |

- Direct executions are not what the game can do: a draw's group count is written by the title's culling on the card.
- Indirect, the index buffer needs a place for each draw, fixed before its index pass runs: one small dispatch a draw
  (`allocv`), then one `ExecuteIndirect` of an indexed draw. Vertex form: -1.68 direct, -1.32 indirect (two turns). The
  thin mesh form needs no such dispatch, because the mesh draw itself keeps the order.
- Depth and shadow programs alone (two of the fourteen, direct, two turns): thin mesh -0.00 and -0.13, vertex program
  -0.08 and -0.15, pulled 0.00 (one turn). Their passes get faster and the compute pass eats most of it. The other twelve (geometry buffer), direct: thin mesh -1.50,
  vertex program -1.64.
- The pulled form's graphics take as long as the whole vertex program's (6.61 against 6.58 ms; thin mesh 5.52) and its
  compute as long as the thin mesh form's (12.00 against 11.84): in these passes the indexed vertex stage itself costs
  the difference, not the arithmetic of the vertex program.
- Where the time goes (indirect, clamps moved): thin mesh compute 12.25 (mesh form 10.33), graphics 5.68 (8.98); vertex
  form compute 11.20, graphics 6.85. The classic form has the cheaper compute pass (only the primitive half) and the dearer
  graphics (the vertex half runs in the graphics queue's vertex stage). Why the vertex stage is dearer than reading outputs
  back in a mesh program was not measured.

## Exact

Every texture the frame writes (526), against the player's programs: no difference beyond run to run for the thin mesh form
the vertex program form and the pulled form (direct), and the indirect vertex form.

## Order of primitives, and the culling

- A mesh draw rasterizes group after group, primitive after primitive. An indexed draw rasterizes in index order. The arm
  keeps it: group g's primitive p is at index `(g * 128 + p) * 3` of the draw's own span, and the draws stay in the title's
  order. So a group may not take its place by arrival (an atomic addition), as the thin mesh form's groups do.
- Meshlet and instance culling stay the title's own compute passes: the arm dispatches the index pass from the same record.
- Per-triangle culling is in the program's primitive half: it runs in the index pass, and a culled triangle is three equal
  indices, as the program already writes it. The declared and set counts are 128/128 in every program, so every slot of the
  span is written every frame and nothing stale can be drawn.
- Nothing is renewed at another pace: every draw is drawn every frame, so nothing can flicker, lag or judder.

## The census of the 8,765 mesh programs (static, DXIL text of the player's translation)

| | programs |
|---|---:|
| mesh-stage containers that were a vertex program on the console | 0 |
| declare and set 128/128, thread i writes vertex i and primitive i, no per-primitive output | 8,765 |
| and no operation that joins lanes but the first-lane read | 8,678 |
| of these, no first-lane read of a value that depends by data on the thread number | 7,349 |
| of these, with such a read (exact only where the value is the same in the whole group: not proven) | 1,329 |
| quad reads, wave ballot or wave operations, group memory (stay mesh programs) | 87 |

So 8,678 have the shape of a vertex program, 7,349 of them by a check of data flow alone (control flow was not followed).

## Memory

The index buffer takes 1,536 bytes a group (32-bit indices: a draw's vertex ids pass 65,535). The thin mesh form's
outputs take 5,632 to 29,184 bytes a group ([geo-place](findings-geo-place-2026-12-23.md)).

## Not measured

The game; the list threads (the classic form binds each draw's tables on the compute side, adds a dispatch a draw and
switches the graphics root signature and back); one prefix dispatch a block in place of one a draw; a form chosen program
by program (thin mesh for some, vertex program for others).

## Run again

`VICTORY_REPLAY_X=vsidx|vspull|vsind[+mcmerge]`, `VICTORY_REPLAY_MESHCS=<hash>,..`; the first two want
`VICTORY_REPLAY_DIRECT`. A set holds `<hash>.idx.dxil` and `<hash>.vs.dxil` (and `<hash>.cs.dxil` for `vspull`). The two
forms are made from the DXIL text of a translation by scripts kept outside Git (`pc-game/pc-geometry/forms.py`). Two traps:
a thin form translated with `VICTORY_MESH_WAVE32` on is a loop over four passes, and as a vertex program it keeps the
last pass only (translate it with `=0`); equal picture digests did not show that, the textures did.
