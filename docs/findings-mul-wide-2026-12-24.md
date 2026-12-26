# The multiply guard taken out where the program itself proves it (24 December 2026)

RTX 4070 SUPER, the recorded street frame (`r1219b`, two title frames), replay only, no game run. Times are ms of card a
title frame; process starts of each arm (eight for the two forms as they stand, three for the older rows) taking turns
under one hold of the card; a difference from the guard everywhere is the mean over the turns, with the lowest and
highest. Every program of the frame was translated anew (1,628;
the 271 linked from pieces from `known-shaders.bin`, as for the count of the cases on branch `claude/mul-count`).

**Since:** the paired programs were looked at, what holds the rest was counted, and one more rule was tried and taken out:
[mul-64](findings-mul-64-2026-12-24.md). The form stays off.

## The answer

- **The exact form is built and off:** `VICTORY_LEGACY_MUL_PROVEN=1`. A pass over the finished DXIL
  (`emit/bitcode/legacy.rs`) takes a test out of a legacy multiply's guard where the module proves it may go.
  **-0.26 ms of card a title frame** (-0.34 to -0.14, eight starts an arm): compute -0.14, graphics -0.11. Under the
  0.3 ms that was set for it to go on by default. Earlier sessions of three starts, with the pass as it was first
  written, gave -0.23, -0.30 and -0.32.
- **With loads trusted** (`VICTORY_LEGACY_MUL_TRUST`, off; 617 programs that met no case in the counted frame), beside
  the exact form: **-0.42** (-0.47 to -0.32): compute -0.20, graphics -0.20.
- The plain multiply in every program, for scale: -1.66 (compute -0.90, graphics -0.77; an earlier session).
- **A first form also wrote `mad(a, b, z)` where only the sign of a zero stood in the way** (`z` the +0 the driver cannot
  prove, [fog-mul](findings-fog-mul-2026-12-24.md)), in compute programs. It read -0.33 and -0.37 in two sessions, but
  **two textures differed in all 12 runs**. It was taken out.
- **The pass as first committed was not exact** (below, "What the first version got wrong").

| against the guard everywhere | frame | compute | graphics |
|---|---|---:|---:|
| **exact** | **-0.26 (-0.34 to -0.14)** | -0.14 | -0.11 |
| exact and trusted | -0.42 (-0.47 to -0.32) | -0.20 | -0.20 |
| plain `a*b` (not exact, textures not compared) | -1.66 (-1.73 to -1.61) | -0.90 | -0.77 |
| first form, with the `mad` (taken out) | -0.33, -0.37 | -0.23, -0.22 | -0.08, -0.12 |

"Frame" is the replay's frame time, "compute" and "graphics" the sums of its commands of those kinds.

**What the frame's shaders write, with the mended pass** (a replay built to dump the buffers too, not committed): 526
textures and 1,445 buffers of up to 64 MiB; 3 larger buffers (545 MB together) are **not compared**. The reference ran 12
times, and 6 more under `--wait-all` and `--wait-lists`; each form ran 12 times in turn with it.

| against the guard everywhere | textures, exact / trusted | buffers, exact / trusted |
|---|---|---|
| the same in all 18 reference runs | 446 of 526 | 1,262 of 1,445 |
| of those, ever different | 0 / 0 | 0 / 0 |
| of the others, further than twice the reference's own spread | 0 / 0 | 0 / 0 |
| of the others, a value the reference never had | 51 / 54 | 142 / 149 |

The last row is the frame's own noise: six runs of the reference against its other six give 46 textures and 155 buffers
with a value not seen (the exact form 49 and 162 on the same split). "The same" means the first three rows.

The graphics programs were translated without `VICTORY_USER_ZERO=1`, which the player's defaults set and `xlate`
refuses (it wants a fresh capture). The effect of that on the gain is not measured. With the player's other switches the
guard set is the lab's, byte for byte.

## The multiply-add with the hidden +0 is not the card's multiply, byte for byte

One compute program, two of its textures, values that differ from the guard's (of 921,600 each; measured with the pass as
it was first written):

| the program written as | first texture | second |
|---|---:|---:|
| the first form (guards gone, `mad` with `z` where the sign is seen) | 138 | 15 |
| guards gone, no `mad` | 0 | 0 |
| **every guard kept, every product `mad(a, b, z)`** | **113** | **32** |
| every guard kept, the guard's +0 replaced by `z` | 0 | 0 |
| every product `mad(a, b, z)`, no guard (`VICTORY_LEGACY_MUL_PROGRAMS`) | 0 | 0 |

The third row differs from the guard only where a factor is a denormal (a zero's sign). On a constructed program, 3,000
pairs of factors gave `mad(a, b, z)` the bits of `a*b` but for one such pair, and a guarded multiply-add showed no
fusing. **Why the textures differ is not known.** The DXIL flag that forbids refactoring changed none of the third row's
counts. So the listed form of the fog programs ([fog-mul](findings-fog-mul-2026-12-24.md)) has to have its textures
compared before it is relied on: there the digest of the picture alone was compared.

## What the proof does

The guard is `select(a == 0 || b == 0, +0, a*b)`. The card's product differs only in value for 0 times an infinity or a
NaN, and in the sign of a zero. A test of `x` goes where `x` is never 0, or where the other factor is finite and the sign
is settled. With one factor proven finite, one test stays of the two.

- **Finite** is proven forward: constants, conversions of integers, saturate and clamps, sums, products, divisions and
  roots of values with proven bounds. Nothing is assumed of a buffer, a texture, a stage input, group memory or an
  undefined value. A quotient whose divisor may be 0 or a denormal has no bound.
- **Settled** is: both factors never negative (so the product is +0 by itself), or nothing that is done with the result
  can tell -0 from +0. By the instruction set, a -0 is told from a +0 by: a divisor (reciprocals, and so atan2), a
  reciprocal square root, the bits once an integer operation reads bit 31 (integer comparisons, right shifts, widening,
  conversion to float) or packs them to 16 bits, the same bits put together with others (`or`, `xor`, sum or difference
  with anything but a zero's bits: the zero's sign lands on a number), a lane's number, every write (buffer, texture,
  render target, depth, stage output, payload, group memory, atomic), a sum, product, minimum or maximum of integers
  over the lanes, and sample coordinates (kept strict). Minimum, maximum, square root, sine, bitcasts, selects, the float
  reductions over the lanes and the arithmetic carry the sign into their result, where it is looked for again. Comparisons of floats, `x * x`, absolute value, cosine, exponential, logarithm and conversion to integer
  hide it.

| guards in the frame's programs | compute | graphics |
|---|---:|---:|
| as written | 624,488 | 140,225 |
| exact: gone whole | 153,256 (24.5 %) | 39,713 (28.3 %) |
| exact: of all tests, gone | 22.1 % | 23.2 % |
| trusted: gone whole | 157,462 (25.2 %) | 46,058 (32.8 %) |
| trusted: of all tests, gone | 23.3 % | 30.6 % |

1,154 of the 1,628 programs differ under the exact form, 1,194 with loads trusted. What holds the rest, as the earlier
pages found: factors that come out of a buffer or a texture, divisions, `rsqrt` and half floats behind them, and a sign
that a write sees. In the paired form (a console wave of 64 as two lanes of a host wave of 32) the guards read as
guards (this page said 4 of 776 did; wrong: [mul-64](findings-mul-64-2026-12-24.md)).

## What the first version got wrong

The pass as committed first (`738b2a281`) took tests out that it had no proof for. A review found the first of these
on the card: a constructed program (`ceil` of 2^-100, times 2^100, squared, times 0) wrote 0 under the guard and NaN
under the pass. The property test compared only what was stored, over programs without `floor`, `ceil` or `trunc`, so it
could not see it. It now also holds **every value the programs compute against the class the proof gave it**, and runs
those roundings, integer operations between values' bits, the signed zero maximum and minimum, dot products, a card that
fuses a multiply-add and one that does not. It failed on each of these before the mend:

| fault | could it reach a picture |
|---|---|
| the bound of a rounding: `ceil` of a value below 0.5 is 1, above the bound taken | yes: NaN for 0 |
| `or`, `xor`, sum or difference of bits was taken to carry a zero's sign as a zero's sign | yes: it becomes the sign of a number, past comparisons and saturate |
| the bound of a quotient by a value that may be a denormal | the bound only |
| the bound of "any finite float" was 2^127, not 2^128 | the bound only |
| a multiply-add the card rounds once gives -0 where two roundings give +0 | a sign, at the edge of the range |

Two more were found by reading, and mended without a case that fails: the reciprocal of an infinity lacked its zero,
and a select's class was not asked again when a value one step behind its operands changed. Of the five, the second and
the fifth change translations (383 programs from the first version's); they take 0.7 % fewer tests out.

A later review found one more, mended since ([mul-64](findings-mul-64-2026-12-24.md)): a sum, minimum or maximum of integers
over the lanes was taken to carry a zero's sign. It changes no translation of this frame.

## The trusted form

Off unset. `VICTORY_LEGACY_MUL_TRUST=<hashes, comma apart>` or `=@<file>` (617 hashes are 10 KB, more than a command line
of the launcher takes). In a listed program, what is loaded from a buffer, a texture, a stage input or group memory, and
the half floats in it, is taken as finite (below 2^24). Divisions, roots, exponentials and logarithms of such values are
still not proven, so their guards stay. **Not a proof.** By itself it changes the listed programs alone; the figures
above are with `VICTORY_LEGACY_MUL_PROVEN=1` beside it. The list (outside Git, `pc-game\mul-wide\trust.txt`) is the 623
programs of the counted frame that ran a multiply and met no 0 times infinity or NaN, less six: the five programs the
reading of the lost plants names (the CPU-occlusion depth pyramid, the tree and grass culls, two wind programs) and one
more wind program. A file that cannot be read, or names no program, is a `WARN`
(`E-GPU-SHADER-CACHE-LEGACY-MUL-TRUST`) in the layer's log.

## A watch run strikes programs off the list; it cannot clear it

A diagnostics build with `VICTORY_LEGACY_MUL_WATCH=1` and the trust list. Every listed program keeps every guard; each
test the trusted form would take out notes a NaN of the product where the test holds, which is all the form would change
in value.

- The log, every 10 s: `looks`, `listed`, `ran`, `nan`; a line with the hashes that ran for the first time; a line for
  each program the first time its NaN flag is found.
- `ran` is one store a wave at **one place** of the program: its first guard with a test that rests on the trust (the
  exact proof keeps it). So that hundreds of programs can be watched.
- **A quiet program is not a cleared one.** Its other guards may never have run, a program whose first such guard is in
  a branch not taken reads as never run, and another scene brings other values (the lost plants of 3/12 were 2 frames in
  2,665). A `nan` line strikes a program off; nothing puts it beyond doubt. The list stays a form that is not exact.
- Struck off for never running, a program loses what rested on the trust only, with `VICTORY_LEGACY_MUL_PROVEN=1`
  beside the list, the form that was timed.
- Translated offline: 617 listed, 599 with watched stores. 151 of them take another thread group under the watch (128
  threads for 32) than as played: the wave operation of `ran`. The first version's watch did the same.
- **Not run.** What the watch costs a frame is not measured. The last 10 s are never read.

## The first preload

With both switches unset every program is byte for byte as before, so an update costs what any translator change costs:
every translation made anew (the frame's 1,628 took 6 s in `xlate` here; `victory preload` was 36 s, not measured again)
and no pipeline compiled for it. With the exact form on, the DXIL of 1,154 of the frame's programs changes, and the driver
compiles their pipelines anew. Measured on the form with the `mad` (1,164 programs changed): the replay's first start compiled
1,023 of the frame's 1,425 pipelines, 212 s wall for the 657 compute ones and 26 s for the 366 graphics ones, against 8 s
with all kept, other agents working on the PC. The whole title has more programs than the frame: not measured.

## How it was checked

- A property test (`bitcode/legacy.rs`): 60,000 random programs (once 1,500,000), 40 sets of values each (±0, ±inf,
  NaN, denormals, the ends of the range), with and without flush to zero, either zero from min and max, a multiply-add
  fused or not, before and after the pass: every value lies in the class the proof gave it, and the stored bits are equal.
  One block a program: the proof's widening in loops was not exercised (it is since [mul-64](findings-mul-64-2026-12-24.md)).
- On the card, a constructed console program (a temporary test outside Git), seven sets of inputs: the form with the
  `mad` gave the guard's bits in all 77 results. That did not show what the textures showed.
- With both switches unset the frame's 1,628 programs are byte for byte as the translator before this change.
- Every set is valid DXIL (guard, exact, trusted, watch) but for five programs that the validator refuses with and
  without this change.
- Gates: clippy with and without diagnostics, `victory-shader`, `victory-xlate`, `victory-gpu` library tests,
  `cargo xtask policy`.

## Not measured, not known

- The game. No run was made.
- Another scene. The exact form is a proof; its gain depends on what is drawn.
- The trusted form without the exact one, timed or compared.

Sets, scripts and logs, outside Git: `D:\VIctory-data\pc-game\mul-wide`.
