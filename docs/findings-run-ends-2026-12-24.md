# The converted draws' runs: a draw that writes textures stays in (24/12, claude/run-ends)

With `VICTORY_MESH_COMPUTE` a run still ended at every draw whose programs write a texture: 38 of the 62 ends of the
recorded frame were one converted pipeline ([runs-whole](findings-runs-whole-2026-12-23.md)). Now such a draw stays, and
a run ends behind it only before a converted program that takes a texture. In the replay arm **-1.08 to -1.24 ms of card
against the player's programs** (the rule before: -0.59 to -0.68), 26 runs in two title frames in place of 62. **That
number does not pay for the title's barriers that record nothing**, which the layer now ends a run at (below): the arm
does not see them, so the live gain may be smaller by an amount not measured. The option stays off: **it has not run in
the game**.

## The texture (read in the capture `rec\r1219b\capture-1`)

- The writer that ended runs is one converted pipeline: its pixel program's `textureStore`, through a view picked by an
  index it reads from a constant in title memory. A small one-channel integer texture, far below the render size. The 16
  other writing draws that ended runs in the first build and the 2 that ended them in the second write textures only too.
- In both title frames it is in the unordered access state from the first command to the last. No barrier names it, no
  copy reads it. It has one shader resource view in the heap, and no barrier makes it readable as one.
- Through the tables, two compute programs reach it, each once a title frame, through unordered views (one loads, one
  stores), in other lists than the pass that writes it, with barriers between. No converted program reaches it through its
  tables.
- **That census does not see a read by a number from memory** (10 commands had no translation to look in). 10 of the 14
  listed programs take textures by a number loaded from a buffer (their DXIL). They declare them float and the written
  texture holds integers, so they probably do not read it (inferred).

## The rule

- A run holds through a draw, converted or not, whose programs write no buffer.
- Where such a draw stores into a texture, the next converted program that takes any texture cuts first. Which texture was
  written is not asked: the writer picks it by a number from memory, and so may the reader.

A dispatch moved in front of a draw otherwise reads buffers (argument records, constants, tables, vertex memory), which
the draw does not write, and writes our buffer alone.

Where each half comes from:

- `HostShader::writes_buffers` (was `writes`): the module declares a buffer store, typed or raw, an atomic (of a buffer or
  a texture), a view's counter or sampler feedback. Code put in a program's place counts as writing.
- `HostShader::stores_textures`: it declares `textureStore` or `textureStoreSample`.
- `MeshCompute::takes_textures`: the compute form takes a texture, through either view.

Over the frame's 1,359 programs the first two equal what each DXIL declares, without and with the player's switches
(`VICTORY_USER_ZERO` left out, which `--retranslate` refuses): 448 write buffers and 911 do not (433 of those store
textures); with the switches 452, 907 and 429. The third is true for 10 of the 14, the 10 whose DXIL has a texture. The
listed programs' DXIL and the writer's are byte for byte what the translator gave before this rule.

## A title barrier that records nothing ends the run too

A program that takes a texture by a number from memory gets no transition from the layer, and a title barrier from
render target or depth to shader resource records nothing (`list::enhanced::needs_wait`). Until now such a barrier did
not end a run, so a later converted draw's dispatch went in front of the draws that wrote what it reads.

**The rule: any barrier or pipeline sync of the title's ends the open run**, whether or not the list records something
for it (`list::title_ordered`, `Rec::title_ordered`; `barrier`, the enhanced groups on the direct and the thin path,
`sync`). Read in code: the thin recorder writes down every call of the groups, one that waits for nothing included. With
the option off: one load and branch.

The frame's line counts the runs that only this ended ("ended by a title barrier that records nothing"): a run open,
nothing worked and no barrier held after the call's own recording. It is an upper bound of the extra runs: some of them
would have ended at later work anyway, or met no further converted draw.

Proof through the layer's own recording (temporary test, player's switches, debug layer silent, 20 rounds of 2 groups): a
converted draw, a draw whose slowed pixel writes a render target, the title's call with one texture barrier (render target
to shader resource, the layer records nothing), a converted draw that reads the texture by a heap index.

| | runs a round | reader reads |
|---|---:|---|
| with the rule | 2 | the new value, 40 of 40 |
| the rule switched off | 1 | the old value, 40 of 40 |

The earlier sequences gave the same results with the rule and without it. Depth was not run (same code path, inferred).
The host texture stays in the render target state for that read, as in the layer: D3D12 does not promise the value, and
the card gave it here.

**What it costs in runs is not known.** The recording `rec\r1219b\capture-1` holds what the layer recorded on the host
list (`docs/replay.md`), so the title's silent barriers are not in it, nor in the replay arm. Only a game run can tell.

## Card (ms a title frame against the player's programs, RTX 4070 SUPER, one process a column, all these arms in each)

| arm (`meshcs+..`) | 1 | 2 | 3 | 4 | runs (two frames) |
|---|---:|---:|---:|---:|---:|
| `mccut+mclayer+mcpure+mchoist` (the rule before) | -0.68 | -0.59 | -0.63 | -0.60 | 62 |
| .. `+mctex` (writers stay, no cut behind them) | -1.25 | -1.14 | -1.17 | -1.12 | 24 |
| .. `+mctex+mcread` (**this rule**) | **-1.24** | **-1.09** | **-1.15** | **-1.08** | **26** |
| `mcmerge+mccut` (barriers alone end a run, every clamp ahead) | -1.22 | -1.10 | -1.15 | -1.12 | 24 |

The player's programs: 21.27, 21.09, 21.09, 21.09 ms, and every arm drew the same picture. One further process is left
out: the script refused it for the spread of its loops (-0.55, -1.09, -1.08, -1.00).

**Textures written**, 12 runs a side in turn: of 526 textures 444 are stable over the player's 12 runs; this rule's arm
differs in none of them, in none of its 12. See below for what that cannot show.

## The layer's own recording (a temporary test outside Git, the player's switches)

With the debug layer on and silent, 2 groups a draw, the outputs read back:

- A draw writes a texture inside a run (a converted one, and one that is not), then a converted draw reads it by a heap
  index, with the title's transition between or with nothing, and behind the converted writer also with a global UAV
  barrier alone: 2 runs, the reader reads the new value.
- **Control:** with that reader said to take no texture, 1 run, its dispatch goes in front and it reads the old value in
  both groups. So the check sees a cut that is missing.
- Writers and converted draws that take no texture, one behind another: 1 run. A reader behind a barrier that ended the
  writer's run: 2 runs, no cut of its own.
- The earlier sequences (a draw that writes what the next dispatch reads; twelve batches in one run) are still right.
- The recorded frame's order of draws through the layer's draw calls: 26 runs, as in the arm.

Not covered: the layer's own transition of a title texture inside a draw's preparation (the test records the barrier, as
the title's).

## The list threads

The recording of the frame's order (685 lists, converted draws indirect and taking textures), timed around the recording
calls, 40 rounds a process, 7 processes an arm in turn, profile `quick`; the median of the medians:

| | two title frames | runs |
|---|---:|---:|
| option off | 4.52 ms | 0 |
| option on, this rule | 5.98 ms | 26 |
| option on, the rule before | 6.11 ms | 62 |

**The option costs some 0.7 thread ms a title frame** (0.8 before). A floor: the test's state is four constants and one
view heap, so what `State::replay` records after a cut is far less than the title's, and no argument clamp is moved in it.

## Not proven

- The game: a run with the camera turning, compared with the option off; memory, the preload of the compute pipelines, how
  many runs a live frame makes, and how many of them the title's silent barriers end.
- **The texture comparison and the picture's digest cannot show a read from before a write**: each loop of the replay puts
  back the frame's start, so a dispatch moved ahead of a write reads what stood there, which with a still camera is
  probably the same value (inferred). The order is checked by the constructed sequences alone.
- The card time of the layer's own recording: the replay runs neither the layer's recording nor `HostPipeline::new`.
- A translator change: every translation is made anew once.

## The two cuts together (24/12, claude/cuts-sum)

This arm with `VICTORY_LEGACY_MUL_PROVEN=1` ([the multiply](findings-mul-wide-2026-12-24.md)). Four sets of the
frame's programs from one translator (1,628 each), the geometry's two sets with the compute and mesh forms of the 14
listed programs; all 14 take the forms with the proof on, and the proof changes their three forms (plain, mesh,
compute), no interface. **The translator switches are the player's, `VICTORY_USER_ZERO=1` included** (ray tracing and
the water replacement aside: the recording has no ray tracing). The translator refuses that one on a recording; this
recording (run `rec-k` of 19/12) was made with it on, so its root constants are that layout's, and a temporary
translator outside Git let it by. It changes 183 of the 1,628 programs; the picture's digest is the one of the sets
without it. RTX 4070 SUPER, replay only, eight process starts an arm in turns that rotate, one hold of the card; ms of
card a title frame, against neither.

| | frame | compute | graphics |
|---|---:|---:|---:|
| neither | 20.89 | 9.38 | 8.51 |
| geometry by compute | **-0.99** (-1.14 to -0.88) | +2.01 | -3.05 |
| multiply proof | **-0.23** (-0.37 to -0.13) | -0.15 | -0.11 |
| both | **-1.21** (-1.42 to -1.08) | +1.82 | -3.10 |

**They add**: both against the sum of the two is +0.01 ms (-0.07 to +0.15 over the eight turns). The picture's digest is
the same in all 32 runs. The geometry reads a little under the table further up (other sets, one process a column).
Sets without `VICTORY_USER_ZERO` gave -1.22 and, built again by a second agent, -1.25 for both.

**What the frame's shaders write** (textures and buffers of up to 64 MiB, by a replay built to dump buffers too, not
committed; the same four sets): 12 starts of each of the four in turn, and six more of neither under `--wait-all` and
`--wait-lists`. Of 526 textures and 1,445 buffers, 444 and 1,260 are the same in all 18 starts of neither, and **none of
those differs under geometry, the proof or both**. That is all the equality there is: the rest vary by themselves. Among
them, a value neither never had: textures 54, 55 and 55 (geometry, proof, both), buffers 157, 149 and 143, and neither
against its own other half 67 and 147. A wrong word inside a 4 KiB piece that already varies would go unseen there, since
the test counts differing pieces, not words. One 640x360 texture was further than twice neither's spread (1 texel) under
each of the three: 3 to 5 texels in three of 12 starts of geometry, 6 in one of the proof's and in one of both's. The
proof is exact and gives the 6-texel content alone, so it is the frame's own order of work (inferred).

**In the layer** (temporary tests outside Git, the code as committed, the player's switches, the debug layer, the
book of the title's pipelines): the 317 pipelines of the listed programs are made through `HostPipeline::new`, all with
a compute side (`Shader::mesh_forms` takes them); two draws each, 634, are **recorded with zero groups into lists that
are never submitted**, none left to the mesh program, the debug layer silent. The debug layer saw recording only:
nothing of this ran on the card, and what the real programs write in the layer is for the game run to show (the replay
ran them). The shader cache, one folder through the four states and back: what it gave was a fresh translation's byte
for byte every time, and a switch made anew the programs that ask for it and no other.

**The preload did not work with `VICTORY_MESH_COMPUTE`** (that switch alone, the multiply's plays no part), and is
mended. `victory preload` names each pipeline before it makes it, by the first name the making comes to, and that was
the compute side's: the 317 pipelines had 14 names, so one of each program's was made and the rest left to the game,
and the library certified none of those asked (0 of 14, against 28 of 28 with the option off). That no preload of the
whole title could end "ready", so that every start of the launcher would go through it again, is inferred from this; it
was not run. The name is now the graphics pipeline's (317 names; 40 of 40 certified with both switches). A name is that
of the pipeline with its compute side: the compute side is made again where the driver answers spent memory, as the
graphics pipeline is, and one the driver refuses for good leaves its pipelines uncertified and the preload not ready,
with `E-GPU-MESH-COMPUTE-PIPELINE-REFUSED` in the log (none so far). The mend is in `pipeline/host/mesh_compute.rs` and
`pipeline/host.rs`; an executable without it, the `pgo use` build of 24/12 included, has the fault.

**The preload**, each row from a cache folder and executable path of its own with nothing but the book of pipelines and
the lists of what earlier runs used (25,985 shaders), the PC with other work, seconds:

| | host pipelines | translation | compile | library | the driver's better code | all | failed |
|---|---:|---:|---:|---:|---:|---:|---:|
| the pipelines earlier runs used (`VICTORY_PRELOAD_ALL=0`, the lab's runs), both off | 12,695 | 64 | 481 | 11 | 845 | 1,403 | 0 |
| the same, both on | 12,694 | 42 | 501 | 11 | 849 | 1,404 | 0 |
| **the whole title** (`VICTORY_PRELOAD_ALL=1`, the player's default), both on, below normal priority, mend included | 92,093 | 42 | 734 | 16 | 2,094 | **2,888** (48 min) | 0 |

The whole title ended "ready" (14,957 of 14,957 in the library, none without a host name, no `WARN`): 13,000 of its
pipelines took 658 s of the compile, the other 79,000 76 s. The launcher waits 300 s at most for the last stage before a
game, `VICTORY_PRELOAD_ONLY=1` 3,600. In the lab's setting both on after both off in one folder made 10,812 of the 12,695
pipelines anew (510 s of compile, 0 failed; that pass's driver stage was stopped from outside and is not timed). What a
player who turns the switches on after a whole-title preload pays is not measured. The run's own preload, later that day, into its copy of the first opening's cache, ended
"ready": 10,811 pipelines new, 834 s of compile, some 29 minutes in all with the PC at other work.

**The run that decides both** was prepared here and not run by this front; runs of it were started afterwards
(`profile\cuts1224-*`, both switches on) and are not read here: `lab\the-run-settings-cuts.sh` with `run-preload-cuts.sh`,
`run-game-cuts.sh` and `cuts-sum\build-run.sh` (outside Git): the first opening's settings, save and camera, and a copy
of its cache, so that the runs without the cuts load the library they had.
