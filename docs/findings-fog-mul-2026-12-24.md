# The multiply guard of the three fog programs: a list that keeps the sign, and what can be proven (24 December 2026)

RTX 4070 SUPER, the recorded street frame (`r1219b`, two title frames), replay only, no game run. Times are ms of card a title
frame in the gather pass (mean; lowest to highest of the three differences), three process starts an arm, the arms taking
turns. The three programs are the classified gather of the froxel fog ([pc-passes](findings-pc-passes-2026-12-23.md)).

## The answer

- **`VICTORY_LEGACY_MUL_PROGRAMS`** (off unset): programs named by their hash get the card's multiply-add with a +0 the
  driver cannot prove, and no guard. In the three fog programs: **-0.39 and -0.43 ms in two rounds**, the plain multiply -0.47
  and -0.44 in the same ones. The sign of a zero is the console's. One difference is left: 0 times infinity or NaN gives NaN
  where the console gives 0. So one live count of NaNs decides it.
- **The exact form** (guard out only where the factors are proven, nothing assumed of a buffer or a texture, the same +0 for
  the sign): -0.15 (-0.17 to -0.14) and -0.11 (-0.25 to +0.04, builds ran beside that round). Not built into the translator:
  the proof would have to be ported there, for less than the 0.3 ms that is above the noise of a live A/B.
- **What holds an exact form is the proof that factors are finite, not the sign of a zero.** With all that is loaded from a
  buffer or a texture taken as finite it gains -0.22; with every factor finite, the whole of it. What the title writes into
  the constants, and the formats of what is bound, can therefore bring back half by this flow; the other half needs ranges
  through the fog's divisions, `exp`, `log` and `rsqrt` (inferred). That route is open, not tried.

## The +0 (seen on the card, `p.cpp` of `xl-mul-probe`)

| the product as | -0 times 3, console +0 | -1e-30 times 1e-30, console -0 |
|---|---|---|
| `a*b` | -0 | -0 |
| `mad(a, b, 0.0)` | -0: the driver folds it ([legacy-mul](findings-legacy-mul-2026-12-22.md) saw the same) | -0 |
| `a*b + 0.0` | +0 | +0, wrong |
| `mad(a, b, z)`, `z` the low bit of `x*(x+1)` as a float | +0 | -0 |

The last one gave the guard's bits on the five pairs of finite numbers tried, with and without `precise`, and NaN on the three
of 0 with infinity or NaN. `z` is +0 for every `x` (the product of two neighbours is even); `x` is the lane's number. No
host word, so no root binding: a recorded frame replays it. It rests on the driver not proving the parity; a driver that did
would fold the `mad` and give the sign of the plain multiply, and no other difference.

## What was timed

| guard kept | pass, round 1 | pass, round 2 | exact |
|---|---:|---:|---|
| everywhere (as played), the pass itself | 1.355 | 1.378 | yes |
| nowhere, plain `a*b` | -0.47 (-0.48 to -0.45) | -0.44 (-0.44 to -0.43) | no |
| nowhere, the listed programs' form (`mad` with `z`) | -0.39 (-0.45 to -0.29) | -0.43 (-0.44 to -0.42) | but for 0 times infinity or NaN |
| where not proven, nothing assumed; `z` for the sign | -0.15 (-0.17 to -0.14) | -0.11 (-0.25 to +0.04) | **yes** |
| the same, loads of buffers and textures taken as finite | -0.22 (-0.24 to -0.21) | | no |
| `fin.py`'s proof on the loop-hoisted translation (the set of 23/12) | -0.04 (-0.10 to +0.01) | | no |

Guard, `fin.py` and the 23/12 set again in a round of their own (no `z`): the pass -0.15 (-0.19 to -0.13) for the proof on the
translation as it is, -0.02 (-0.07 to +0.02) on the hoisted one. Other builds ran beside some rounds: the frame figures moved
by up to 2 ms from turn to turn there, so only the pass and the kinds are quoted.

The picture's digest was the same in every arm, which proves nothing about exactness (AGENTS.md).

**23/12's -0.005 for the loads-finite proof** was that proof on the loop-hoisted translation (`licm.py`: 195 raw loads against
255 in the first program). The hoisting is what takes the gain; why the driver pays differently there was not looked at.

**The first version of this page was wrong** where it said the sign of a zero alone held an exact form to -0.22 and that
reading the title's constants would therefore not help. That held only with the guard as the one way to get +0.

## The same form in every program of the frame: a lead, not built into any run

All 1,359 programs of the frame listed, against the same translator with no list (turns 2 and 3; the first turn built pipelines):

| the multiply | compute | graphics |
|---|---:|---:|
| `mad` with `z` in every program | -0.87 | **+0.3 (a cost)** |
| plain `a*b` in every program (`VICTORY_LEGACY_MUL_PLAIN=all`) | -0.89 | -0.78 |

The 799 compute programs alone listed (672 of them hold such a multiply), in another round: compute -1.05 and -0.98 in turns 2
and 3 (the first turn's arm without a list was spoilt), the frame -0.6 to -1.2; the fog gather is some 0.4 of it. So in compute the form keeps the whole plain gain with
the console's sign, and in graphics it loses to the guard itself (why was not looked at). Not exact for 0 times infinity or
NaN, never run in the game, and vegetation vanished live with the plain multiply in every program (3/12): a NaN count over
these programs comes first. The list takes them as it is.

## Where the factors come from

Guards in the three programs: 597, 534, 364.

| | first | second | third |
|---|---:|---:|---:|
| a value by itself (x*x: no guard) | 31 | 29 | 22 |
| exact form: guard gone, `mad` with `z` | 93 | 83 | 61 |
| exact form: one test of two, `mad` with `z` | 85 | 55 | 22 |
| exact form: kept whole (neither factor proven) | 388 | 367 | 259 |
| loads taken as finite: kept whole | 252 | 242 | 182 |

- Behind a factor, through what only moves a value: other products, fused multiply-adds, sums and differences, raw buffer loads,
  sampled textures, `max`, `saturate`, bit operations, and **divisions (106, 96, 74)**, `exp`, `log`, `sqrt`.
- The divisions, `exp` and `log` are the fog's own formulas (transmittance, powers written as `exp(y*log x)`, divisors of the
  form constant plus a number read from a buffer). Nothing at translation says what such a number can be.
- Textures bound to the first program in the recorded frame include float formats that can hold an infinity or a NaN
  (`R11G11B10_FLOAT`, `R16G16B16A16_FLOAT`, `R32G32_FLOAT`, `R32_FLOAT`, `R16_FLOAT`, depth) beside formats that cannot
  (UNORM, sRGB, BC, `R9G9B9E5`). The translator does not know the format of what is bound, so a format proves nothing for a
  translated program. The other two programs' bindings were not listed.
- What the title's code writes into those buffers was **not read**.

## The list, and what an opening of the game can tell

- `VICTORY_LEGACY_MUL_PROGRAMS=<hash>,<hash>,..`, written and read as the mesh programs' list. Translated offline with the
  list: the three programs have no guard and 597, 534 and 364 `mad`s on one `z`; the other 1,356 of the frame are byte for byte
  as without it, and without the list the three are byte for byte as before this change.
- With `VICTORY_LEGACY_MUL_WATCH=1` (a diagnostics build) the listed programs keep the guard and are the only programs
  watched. One line each at the first frame and every 10 s: `looks`, and how many of them found `ran` (a guard gave 0: the
  program ran and the watch reaches it) and `nan` (a NaN made 0: all the list would change). They are looks with at least one
  hit, not hits: the card's atomics are not known to work in that memory. The sign of a zero is not counted for them.
- `ran` above 0 with `nan` at 0 means the list would have given those programs the same results **up to the last look**. The
  game is ended from outside, so what was flagged after that (up to 10 s) is never read.
- The watch was checked offline only (two stores a guard in the three translations); its lines have not been seen from a run.

`victory replay --retranslate` and `xlate` translated programs without their names, so `VICTORY_LEGACY_MUL_KEEP` and the watch's
counters did nothing there as written. Both name them now, as the game does.

## Files, outside Git

Scripts (`hz.py` the proven forms, `exact.py`, `prove.py`, `passturn.py`, `tr.sh`), DXIL text, sets and logs:
`D:\VIctory-data\pc-game\fog-mul`. The words for the run's settings, build and run, with the three hashes:
`D:\VIctory-data\lab\fog-mul-words.txt`.
