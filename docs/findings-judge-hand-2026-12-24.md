# The hand-written programs judged on the recorded frames: root views for their constants (claude/judge-hand, 24/12)

Code and reading only: no build, no dxc, no replay, no card, no game. Nothing here is compiled or measured.

## What was in the way

The frames were recorded with `VICTORY_ROOT_CBV=1`. The translation reads some constant buffers of tables through root
views (root SRVs `t0..` in space 2), and the heap entry of such a buffer is null. A hand-written program reads it from
the heap, gets zeros and stops early (findings-tq-shaders). One game run was planned for a recording without root views.
**That run is not needed**: the program now reads through the translation's own root views.

## The form (read; not compiled)

- **Which buffer is which.** `<hash>.iface` lists the promoted entries `(root parameter, dword of the table)` in register
  order. The set of the lab whose code lies byte for byte in the recording's `shaders.bin` has that file for 83 of the 96
  compute and pixel programs that have a hand form (seen), all ten dearest among them.
- **In the program** (`compile-replace-shaders.py`, second argument: the folder of `.iface` files, default
  `<root>/iface`). Every constant read of the fork's sources goes through two readers of the prelude. Each first
  compares the heap slot with the slot of each view's table entry, computed at the top of `main` from the same user
  data dword the source uses. Equal slot is the same descriptor, so both ways give the same bytes. Else it reads the
  heap as before. Some sources take such an entry as a raw buffer (the fork's host has a raw view there; ours has
  nothing raw in that slot): the raw opener marks these slots as constants, so they are read through the root view too.
  The fog gather does so with one of its five.
- **Pixel programs with five user data rows** (four of the ten): the fifth row is the fork's own words, all zero here.
  The block is declared with four rows and copied into an array of five, with zeros in the last.
- **In the layer** (`pipeline/replace.rs`): a `.rootviews` file beside the container keeps the translation's promoted
  buffers, in the file's register order, so live it reads through the same root views. What the slot comparisons in
  front of each read cost (up to 8 for these ten, 12 in the translator's cap) is not measured. The loader refuses a file whose set of
  views is not the translation's, or whose root signature would pass the translator's caps.
  `VICTORY_REPLACE_ROOT_VIEWS=0` refuses such files. A file with no `.rootviews` is taken as before. A file with one
  needs `VICTORY_ROOT_CBV=1` (the player's setting): with it off the layer refuses the file and translates.
- **Two ways to a silent wrong read, closed in the script:** a source with no user data block to take its tables from
  now fails to compile (it got a `.rootviews` file and read the null heap entries), and so does one that declares a raw
  buffer of its own in `space2` under the number of views (the container check could not tell it from a root view).
  None of the 82 sources is of either kind (seen).
- A source with no `.iface` compiles to the same text as before (seen: 110 of 110 non-`rt` sources).
  82 adapt with root views and none fails to adapt. Whether dxc takes them is not known.

Limits (read): a root view has no size, so a read past the furthest byte the console program reads gets what lies there,
as in the translation. A constant buffer the translation did **not** promote and a source reads raw is not caught
here; the replay's comparison shows it.

In a replay, a table the translation reads nothing else of has no user data dword, so nothing sets that root constant.
This is so for the table of root parameter 2 in all six material and terrain programs of the ten (seen in their
`.iface`). The source and the slot comparison read the same root constant, and each of the six uses that table for one
constant buffer only (read), so the right root view is found whatever it holds. Live the layer sets it.

## Equal by reading

"Equal" is: same writes for every input. Translations read: the disassembly of the recorded code. Cost: ms a title frame
of the live turning view (28 frames of one run, `run-card/read_passes.py` with its cut at the DLSS command, 25.6 ms of
card work a frame; the run's older `passes.txt` cut frames by the title's frame count and reads 8 to 33% higher for
these), whole pipelines; **a G-buffer pipeline's time is mostly its mesh half,
which has no hand form**.

| program | cost live | equal | what differs | compare |
|---|---|---|---|---|
| sun shadow cascade tiles | 0.576 | no | averages the shadow edge over two or four angles: a picture change (its header and `edge_pair`) | ceiling only; the shadow outputs by eye |
| G-buffer, material A (two pipelines) | 0.662 | no | 27 half-precision conversions of interpolated attributes left out; hardware interpolation | all G-buffer targets |
| classified fog gather | 0.678 | no | order of the sums changed (lights apart), reciprocals kept; within 1e-4 by the note handed to this task, not re-read in a source | the 12 texture stores, largest difference |
| G-buffer, material B (two pipelines) | 0.524 | no | 17 such conversions left out | all G-buffer targets |
| screen-probe GI sampling | 0.276 | no | non-finite inputs guarded to 0; finite inputs: not decided (loops unified) | its texture stores; count non-finite |
| terrain G-buffer 1 | 0.309 | no | all 8 half-precision round trips of the translation left out | all G-buffer targets |
| foliage G-buffer 1 | 0.290 | no | the console's zero times anything rule dropped (0 x inf gives NaN); finite inputs: not decided (`ddx_coarse` for quad reads) | all G-buffer targets |
| foliage G-buffer 2 | 0.280 | no | the same | the same |
| terrain G-buffer 2 | 0.261 | no | all 8 round trips left out | all G-buffer targets |
| irradiance-cache gather (`rt`) | 0.153 | not decided | `precise` dropped on reciprocals, lanes numbered otherwise; measurable before this, the proof harness judges it | proof harness |
| temporal GI accumulation | 0.136 | no | tonemap denominators floored at 1e-4 (finite bright history differs too), non-finite taken as 0 | its history stores |

**None is shown equal by reading**: of the ten dearest, nine differ and the ray-query gather is not decided; temporal
GI, the eleventh and the tenth of the card turn, differs too. So none can be on by default as it is. The gain that can be on by default from
these forms today is 0 ms; what each would gain as a named option is not measured. The four material programs can be
made to match on the conversions by putting them back (and interpolating as the translation does): worth it only if
their timing shows a gain.

The screen-probe and temporal programs expect the fork's host to merge two console groups in one. Ours does not, so
half their threads leave at once: their times here are of a handicapped form.

## Checks when the PC is free

In the worktree `D:/VIctory-data/worktrees/judge-hand` (Git Bash). Outside Git: `lab/code-only/judge-hand` holds a copy
of the sources with their `.iface` files, and `card-turn.py`.

```
export VICTORY_DLSS_SDK='<main checkout>\third_party\dlss'
cargo clippy -p victory-gpu --all-targets --locked -- -D warnings
cargo test -p victory-gpu --locked pipeline::replace
cargo xtask policy
python -B D:/VIctory-data/lab/code-only/judge-hand/card-turn.py build
python -B -I D:/VIctory-data/rea/rt-native/tools/card-line.py judge-hand python -B -I D:/VIctory-data/lab/code-only/judge-hand/card-turn.py card
```

The card turn uses the existing replay executable (the replay takes containers only). Order of arms, by gain to be had
and nearness to exact: fog, material A, material B, foliage 2 and 1, screen probes, temporal GI, terrain 1 and 2, sun
cascade, then all ten. Look first at `swapped`/`refused` for each arm: an arm refused is no measurement. A program that
reads wrong constants shows as large differences in `far.py`'s lines. Then: does it beat the noise of base against
base2.
