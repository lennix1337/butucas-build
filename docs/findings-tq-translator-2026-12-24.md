# Tequila's shader translator, gone through for this tree (24 December, claude/tq-translator)

Source: github.com/recompdev/tequila, head `520ac57d5` (v0.6.0), GPL-3.0-or-later, `crates/larp-shader` (137 commits listed,
messages of the mends and speed commits read, diffs opened where a fault or a candidate hung on them) and its hand-written
replacement programs where a mend lay there. Its figures are of another PC: none is used as a result here. No game run.

**No card gain was measured; one candidate is not measured** (a dead wave leaving early in the split form, below). What
is worth taking is three mends of the replacement pack's programs and that one measurement.

## What came in

| Mend | Where it is | State |
|---|---|---|
| A table's constant buffer read at a computed place is bounded again (their `a777eb6`, `abfdbaa`) | `claude/tq-card`, the same day, so that it has one writer (`VICTORY_CBV_BOUNDS=1`) | built there, **off by default**, as a trade for the owner: it takes a root view from 341 of 1,359 programs of a recorded frame, some 1 thread ms a title frame by arithmetic (their page); not measured |
| The lamps' shadows no longer decide a tile by half of it, their history flags are no longer cleared under the other half's read, and four of them no longer read an unordered group word (their `2339fcd`, from VODKA `2d978926` by hodenbaer) | the replacement pack, outside Git | see below |
| The checkerboard shadow-ray program waits for the group's writes before it reads them: two barriers (their `9c0cd54`, from larp-more-better v0.6.3) | the replacement pack, outside Git | see below |

### The lamp-shadow and shadow-ray programs of the pack

One lamp program runs 64 threads, two waves of 32 where the console has one of 64: each half tested uniformity, summed the
visibility and divided by 64, so a tile could come out dark or wrong. The same two waves read the tile's history flags
while each also cleared them; the flags are now written once, after the join, by the tile's writer lane. Its four siblings
have one lane write a group word that all read with no barrier. The shadow-ray program is one wave: its lanes read the
tile's count and each other's depths past a branch's join with no barrier, which the console's lockstep wave did not need
(larp-more-better saw whole 8x8 tiles take the other path; not seen on this PC).

The pack that builds embed (`shaders-replace\out`) is **not** what `shaders-replace\src` builds to: it is a build of VODKA
v0.8.1's texts. Checked for all of its 65 programs: a build of those texts with the mends differed from the installed
pack in the two `.dxil` mended last and in nothing else (the `.userdata` files taken from `src\`). That closes "why the two
are apart is not traced" of the findings of 22/12.

**The pack's one source folder is `D:\VIctory-data\shaders-replace-v081`** (its README has the command): those texts with
the mends. `src\` holds none of them and has another shadow-mask byte layout: do not build the pack from it.

**Shown on the card** (proof harness, a made scene, 32 seeds of one group, the player's switches, f32 to f16 to nearest;
two runs of each shipped and mended program):

- On the console-layout texts with strict float rules, the 64-thread lamp program and the shadow-ray program, mended,
  write what the translation writes (0 words differ, 0 change from run to run). So do they as they were before the last two mends: **the harness does
  not show those two races**, both are read in the code. It did show the 64-thread program's missing join (before it, the
  program's own output changed from run to run in 4 words; after, all five lamp programs equal the translation and nothing
  changes).
- On the shipped texts, old against new: **every word of every written view of the first seed is the same** for all six
  (163,840 words a lamp program, 98,304 the shadow-ray one). Against the translation the shadow-ray program agrees and the lamp five differ by
  the same counts before and after (1,038, 525, 525, 1,050, 517: the byte layout below).
- Card ms of the replacement in that scene, shipped to mended (the two runs): the 64-thread lamp program 0.0151/0.0147
  to 0.0108/0.0108; its four siblings 0.0086/0.0078 to 0.0081/0.0084, 0.0087/0.0088 to 0.0090/0.0089, 0.0110/0.0106 to
  0.0105/0.0103 and 0.0071/0.0070 to 0.0067/0.0070; shadow rays 0.0126/0.0127 to 0.0130/0.0127. No cost seen. These are
  not game times.
- With the 128 groups of the shadow-ray program's shape the made tiles collide between groups and the translation differs
  from itself, so that shape proves nothing.

Not run in the game. `claude/tq-shaders` made the same two barriers on its own the same day; its build is byte for byte
this one.

**Where it is** (all outside Git): six `.dxil` of `shaders-replace\out\rt` are replaced, the shipped ones kept in
`shaders-replace\out.bak-1224-tq`. The next build of the program packs them; the player's installed one is unchanged.

**Open, found on the way, a picture question for a run with rays on.** VODKA v0.8.1's texts write the shadow-mask byte in
a layout of their own (their issue 2806: square blocks round lamps), not the console's. Nine programs of the path read or
write that byte: the pack replaces five; two compute replacements and two programs Tequila rewrites in its translator are
translated here and keep the console's layout. Where both run in one frame, one reads the other's byte wrongly. Which of
the four run with rays on is not known; nothing was changed. The two ways out: the pack built from the console-layout texts
(`src\`, equal to the translation on the card), or the four translated programs moved to the pack's layout (program facts,
outside Git).

## In already (checked in this tree)

- Cube-array lamp profile, rounded point samples, half-wave shadow body, submerged volume columns, sun tile pack
  (`emit/title_rules.rs`, keys in the embedded `title.toml`). This PC's local title override (`local.cmd`) holds a
  `title.toml` without those keys. The installed program takes them from the `more.toml` beside it, and this tree's
  launcher no longer passes the override on. They would be off in one case: a program built from this tree, started by the
  older launcher of `main` with that `local.cmd` (the log then lists the keys lacked).
- A missed ray's hit data is not read (`emit/rayquery.rs`; the pack's v0.8.1 texts have their guards).
- Shared memory bounded to its allocation; helper lanes taking their own value in first-lane and code reads
  (`VICTORY_HELPER_OWN`); the loop exit for dead lanes (`VICTORY_LOOP_LANE_EXIT`); 16-bit depth and normalised codes; the
  zero row against stale constant reads (`VICTORY_USER_ZERO`); water group memory set before use (`VICTORY_WATER_INIT`).
- Mesh wave32 fold, paired form with early exit, waterfall forms, static samplers, the proven legacy-multiply guard
  (`VICTORY_LEGACY_MUL_PROVEN`, off).

Their constant-row mend (`854e2b1`) is about root constant buffer views; ours are promoted as raw views (read, not measured).

## Left out, and why

- **A dead wave leaving at the console's early-out in the split form** (their `069c22f`, `by_hash/stripped_gone.rs`): item 2
  of the review of 22/12, **not built and not measured**. Their list was chosen after faults, not for speed, with no time
  given; a general form needs the branches the split form leaves out tracked through the program (theirs is some hundreds
  of lines and a list by program). **The ceiling, measured** (each compute dispatch timed alone, ms a title frame, the
  programs of their list that the frame runs): 3.6 to 4.4 on the street frame `r1219b` (three runs of 22/12; 0.6 of it is
  a water program the player replaces), 2.90 on the ray frame `turn-card3-1120` (two runs). The gain is only the part of
  it that dead waves spend: **the share of dead waves is not measured** (no tool here counts them; it takes a counter in
  the translated programs). That count comes first.
- Pressure, sinking, rematerialisation, tune tables by program: static counts, keys by program, no register measure here.
- Load widening, vector loads, group-memory preload, load hoisting: the driver joins neighbours itself; measured flat here.
- Known-bits and uniformity folds, handle reuse: our exact passes measured +0.02 and +0.39 ms. Waterfall work: 0.00 ms.
- Native 16-bit and half lanes: the card runs 16- and 32-bit scalar arithmetic at one rate.
- Guard of `1 / (1 - max f0)`: we keep the legacy multiply's guard by default.
- Wave scan after lane loops: our replay kept every key in order; their three sibling programs were not checked that way.
- A helper lane's `v_readlane` in pixel programs: none in the recorded frame spins; a helper's own value would not be exact
  outside a waterfall.
- Own light walks (0.01 to 0.05 ms by their estimate), whole ray-table places (past 5.6 million traced pixels only), two
  console groups a host group (2 of 799 compute programs of the frame qualify), mesh thread bounds (nothing to clamp here).
- Table-SRV and sampler promotion, compact tables: their root layout, not ours. RenoDX, Beer RR siblings: features.
- Terrain descriptor clamp (`cb6faaa`): in a hand-written pixel replacement of theirs that our pack does not have.
- Road gradients, finite bloom and decal guards: off or unmeasured in theirs; no such fault on record here.

**Not checked:** their tiled shadow classifier rules (`9c0cd54`, tile counts lost when thread 0's tile is dead). Three of
those programs are in our recorded frame and have no rule; we translate the console program as it is, and whether the split
form loses counts there was not proved either way. The same commit changes their hand-written texts of two of them; our
pack holds neither. Fixed constant reads past the view's size (`24d0938`): not counted.
