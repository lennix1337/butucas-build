# The converted draws' runs: a draw that writes nothing stays in (23/12, claude/runs-whole)

With `VICTORY_MESH_COMPUTE` the layer ended a run at every draw that is not converted, and the option cost 1.9 to 2.0 ms
of card ([clamps-ahead](findings-clamps-ahead-2026-12-23.md)). Now a draw whose programs write no buffer and no texture
stays inside the run, and a batched argument clamp goes ahead of it. In the replay arm of that rule: **-0.60 to -0.66 ms
of card against the player's programs**. The option stays off: **it has not run in the game**.

**Mended on 24/12, after a second reader:** the first build never moved a clamp for the player. The player's defaults use
the clamps' places again (`VICTORY_INDIRECT_BATCH_REUSE_SCRATCH=1`), and that build refused to move one whenever they do,
so the player's layer made 78 runs, not 62: the arm without the clamps, -0.35 to -0.44 ms, under the 0.5 ms this option had
to show. Its layer check ran without the player's switches and did not see it.

## What ended the 219 runs

Frame `rec\r1219b\capture-1` (two title frames, 1,968 converted draws), the arm that ends a run where the layer did:

| ends a run | count | what it writes | verdict |
|---|---:|---|---|
| indirect mesh and indexed draws, direct mesh draws | 211 | 195 nothing in any stage; 16 a texture, from the pixel stage; none a buffer, a counter or a stream | the 195 stay; the 16 end the run (which texture is not known before the draw runs) |
| barriers | 6 | | end it |
| argument clamps | 2 (22 once draws stay) | our scratch places and the list's budget | the batched one goes ahead of the run |

The run's compute reads the argument record, root constants and views, descriptor tables and vertex memory, and writes our
buffer alone. A draw changes none of what it reads but by a write through an unordered view; render targets and depth
cannot be read without a barrier, which ends the run. What a draw's preparation records of ours beyond state (a copy, a
barrier, a clamp, a query) marks the list and ends the run as before.

## The rule

- **What a program writes** is said by the translator (`HostShader::writes`: its module declares a DXIL operation that
  writes a resource). Over the 1,359 programs the capture's translation made, it equals what each DXIL declares and calls
  (881 write, 478 do not). Code put in a program's place (`VICTORY_AB_SHADERS`, `VICTORY_NATIVE_PASSES`,
  `VICTORY_SHADER_REPLACE`) counts as writing.
- A draw that is not converted stays if its pipeline is the one bound, none of its programs writes, and nothing but state
  was recorded since the run's own draws, no barrier held (`State::mesh_run_holds`).
- A converted draw whose pipeline writes ends the run after itself. **Before, the layer kept it in**: one listed pipeline's
  pixel shader writes a texture, and later dispatches went in front of it.
- A batched clamp met in a whole run is recorded at the end of the list before the run, which stays open until the run
  ends (`Rec::run_front`). It stays where it is (and ends the run) before the list's budget is zeroed, and where the place
  it takes is one the run reads: with the places used again a list has 8 of them, so the eighth batch from the one opened
  last before the run takes that one's place (`HostList::next_batch_unread_by_run`). The clamp of one record and the
  windows are not moved.

## Card (ms a title frame against the player's programs, RTX 4070 SUPER, three processes, all arms in each)

| arm (`meshcs+mccut` and ..) | 1 | 2 | 3 | runs (two frames) |
|---|---:|---:|---:|---:|
| `mclayer` (the layer as it was) | +1.96 | +1.94 | +1.98 | 219 |
| `mclayer+mcpure` (the draws stay) | -0.44 | -0.40 | -0.35 | 78 |
| `mclayer+mcpure+mchoist` (**the rule, as built**) | **-0.66** | **-0.66** | **-0.60** | **62** |
| `mcmerge` (barriers alone end a run, every clamp ahead) | -1.16 | -1.17 | -1.12 | 24 |

The player's programs: 21.17, 21.13, 21.06 ms, and every arm drew the same picture. **The draws alone are under 0.5 ms;
with the clamps they are over it.** What ends the 62: 38 the writing converted draw, 22 barriers, 2 other indirect draws
that write. `mcpure` reads its list of programs that write nothing from `VICTORY_REPLAY_MESHCS_PURE`, one code hash a
line, made from `dxc -dumpbin` of every program of the frame (the same test as the translator's).

`mchoist` moves a clamp by the layer's rule of the places: it counts the batched clamps of the recorded list as the layer's
cursor. In this frame the rule never refuses one (30 clamps moved; a list has up to 15, no run reaches the eighth), and
none of `mcmerge`'s moves passes a place its run reads either. The arm records what the layer records but for two things,
both read in the code: the arm leaves a wait for shader writes where each moved clamp stood (the layer records none
there), and its compute lists carry the arm's own state replay.

## Textures written

12 runs a side in turn, 526 textures. With the rule's arm as mended: 442 stable over the reference's 12, **the rule differs
in none**. (Before the mend the arm made the same runs in this frame: 444 stable there, the player's programs differing in 3, in 1 run each.)

## The layer's own recording (a temporary test outside Git, debug layer on and silent, the player's switches)

Every switch of `play-defaults.txt` set, and `VICTORY_MESH_COMPUTE`.

- A constructed sequence with its own pipelines: converted draws, a direct mesh, an indirect mesh and a vertex draw that
  write nothing, an indirect draw of another buffer (a new batch), then a draw that writes what the next dispatch reads.
  2 runs, the 3 draws stayed, 1 clamp went ahead, every one of 21 groups read its right value.
- The same with that program said to write nothing: 1 run, and the 2 groups after it read the old value (7000 where
  507000 is right). The check sees the fault the rule prevents.
- Twelve converted indirect draws of twelve buffers, each its own batch: 2 runs (the eighth batch after the first stays),
  10 clamps went ahead, all 78 groups right and none beyond. With the rule of the places taken out: 1 run, 11 moved, and 32
  groups beyond the records' counts (the first draws read the later batches' records). With
  `VICTORY_INDIRECT_BATCH_REUSE_SCRATCH=0`: 1 run, 11 moved, all right.
- The recorded frame's order of draws and other work, as the arm read it (685 lists), driven through the layer's draw
  calls with pipelines of those classes: **62 runs, as in the arm**, 3,282 other draws inside them. This gives the layer
  the order, not the title's state; its clamps are not in it.
- The check found that a direct mesh draw asked after the list's mesh interface was taken never stayed (taking it counts
  as work of the list): it is asked before.

## Not proven

- The game: a run with the camera turning (hair, foliage, shadows; p50 and p95), memory, the preload of the compute
  pipelines, how many clamps go ahead there (the frame line counts them).
- The card time of the layer's own recording: the replay runs neither the layer's recording nor `HostPipeline::new`.
- Thread time. The page of the build measured +0.6 ms a title frame for 20 runs; the frame here makes 31.
- A translator change: every translation is made anew once.

## Not taken

38 of the 62 ends are one converted pipeline whose pixel shader writes a texture. D3D12 shows an earlier draw's unordered writes to a
later draw's reads only across a barrier, so no valid program could see the order change; a rule that lets texture writers
stay would rest on that, and on the layer's texture states being right. Not built: the rule here cuts wherever what is
written is not known. The barriers-alone arm (-1.12 to -1.17) is its bound.

**Built on 24/12**, without knowing which texture: [run-ends](findings-run-ends-2026-12-24.md).
