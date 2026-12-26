# Moving the clamps in front of a run: not built; the layer cuts its runs at every other draw (23/12, claude/clamps-ahead)

The brief: with `VICTORY_MESH_COMPUTE`, move our argument clamps in front of the run they split (0.24 to 0.3 ms in a
replay arm, [geo-build](findings-geo-build-2026-12-23.md)). In the form the layer records, the move gains nothing, so it
is not built. The same count shows that the option as built **costs** card time.

## The arm was not the layer's form

The arm `meshcs+mccut` ends a run at barriers alone. The layer ends it at anything recorded through `Rec`'s `Deref`
(`draw/mesh_compute.rs::State::mesh_compute_in`, `Rec::worked`), and the title's other draws are recorded so. The arm has
two words more: `mclayer` ends runs where the layer does, `mchoist` moves the batched clamps in front of an open run, by
the same move as `mcmerge` (which moves every clamp). One difference from the layer is left: new descriptor heaps end a
run in the arm, where the layer gives them to the compute list; no run of this recording ended so.

Replay of `r1219b\capture-1` (two title frames, 1,968 converted draws, the 14 programs):

| form | runs | clamps moved | what ends them |
|---|---:|---:|---|
| `meshcs+mccut` (the arm) | 40 | 0 | barriers |
| `meshcs+mccut+mclayer` (the layer) | 219 | 0 | other indirect executions 184, other mesh draws 27, barriers 6, clamps 2 |
| `..+mchoist` or `..+mcmerge` (the layer with the clamps moved) | 219 | 2 | other indirect executions 186, other mesh draws 27, barriers 6 |
| `meshcs+mcmerge+mccut` or `meshcs+mchoist+mccut` (the clamps are all batched ones) | 24 | 30 | barriers |

The layer's own recording was asked too (a temporary test outside Git, debug layer on and silent): four listed draws
in a row make 1 cut; with a draw of a program that is not listed between them, 2. It recorded direct mesh draws only;
that every indirect execution ends a run is read in the code.

## Card (ms a title frame against the player's programs in the same process, RTX 4070 SUPER, three processes)

| arm | 1 | 2 | 3 |
|---|---:|---:|---:|
| `meshcs+mccut` | -0.87 | -0.79 | -0.86 |
| `meshcs+mccut+mclayer` | +1.97 | +2.05 | +1.95 |
| `meshcs+mccut+mclayer+mchoist` | +1.98 | +2.03 | +1.93 |
| `meshcs+mcmerge+mccut` | -1.12 | -1.04 | -1.13 |

The player's programs: 21.13, 21.01, 21.13 ms. The picture's digest is the same in every arm (textures were not compared
here). Two earlier sets of three processes (the first build of these words, and a second reader's) read the same within
0.13 ms an arm.

## What follows

(The steps below were taken by [claude/runs-whole](findings-runs-whole-2026-12-23.md).)

- Moving the clamps alone: 0.01 lost and 0.02 gained twice. Under the 0.2 ms the brief asked for.
- `VICTORY_MESH_COMPUTE` as it is in the set must stay off: +1.9 to +2.0 ms of card in this model, not -0.9. It was never
  run in the game. The thread time measured for it (+0.6 ms) was for 20 runs a title frame, not the 110 the layer makes.
- For the option to pay, a draw that is not converted and stores nothing has to stay inside the run. Not built, not
  proven, and whether the draws that end runs today store nothing has not been checked: the 0.8 to 1.2 ms of the arms
  is not promised by that step. The arms that let those draws stay (`mccut`, `mcmerge+mccut`) also let copies and clears
  with no barrier stay; the layer's rule would have to say which of those it takes.
- Moving the clamps is worth its 0.2 to 0.3 ms only after that. Read in the code, for who builds it: only the batched
  clamp can move (the clamp of one record writes one scratch buffer at offset 0, which an earlier draw of the run may
  read); batch slots are new at every batch unless `VICTORY_INDIRECT_BATCH_REUSE_SCRATCH` wraps them; the budget's
  zeroing must already be recorded; `refresh` records nothing in the list (it is deferred to the submission).
