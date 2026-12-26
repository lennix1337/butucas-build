# The legacy multiply's zero guard: its bound, and what is exact (22 December 2026)

RTX 4070 SUPER. Everything is the replay of the street frame of 19/12 (`r1219b`, two title frames) with the player's
switches, every one of its 1,359 programs translated anew, or a compute microbench. No game run was made.

## The bound

All 1,359 programs with `VICTORY_LEGACY_MUL_PLAIN=1` against the same programs guarded, picture bytes equal. **-0.9 to
-1.7 ms a title frame: the two sessions of the day do not agree on the size.**

- First: 21.43 to 20.54 ms (-0.89; compute 10.28 to 9.40, graphics 9.08 to 8.60). Noisy, one of three rounds spoilt by
  company on the card; its clean rounds alone give -0.9 to -1.4. One compute program was half of it (1.29 to 0.88 ms);
  no mesh or pixel program held more than 0.1.
- The review's, same sets, one process a set, two rounds: 21.87 / 21.70 guarded, 20.20 / 20.30 plain (-1.4 to -1.7,
  mean -1.5; compute -1.0).

Plain is not exact and stays off.

The census (`VICTORY_SHADER_CENSUS`): 12.54 M host instructions, 2.31 M of them the guard's (18.4 %). In the DXIL:
583,268 guards that test both factors, and 181,443 that test one: 114,361 against a constant factor, the rest a value by
itself.

## What NVIDIA makes of each form

Compute microbench, 1.07e9 multiply-adds on inputs from a buffer, strict float flags as the translator writes them
(`D:\VIctory-data\tools\xl-mul-probe`), median of 13:

| form of the product, then `+ z` | ms | exact |
|---|---|---|
| `a*b` | 0.159 | no |
| `select(a==0 \|\| b==0, 0, a*b)` (what is written) | 0.334 | yes |
| the same as nested selects, or `select(a!=0 && b!=0, a*b, 0)` | 0.334 | yes |
| `select(min(abs a, abs b)==0, 0, a*b)` | 0.388 | yes |
| operands selected, both | 0.445 | no (sign) |
| NaN test on the product, then select | 0.310 to 0.434 | only with more tests |
| `select(a==0, 0, a*b)` | 0.291 | only where b cannot be zero against a negative `a`, and `a` is finite |
| `fma(a, select(a==0,0,b), 0)` (`a` finite) | 0.270 | no (sign), below |
| `fma(a, b, +0)` (both finite) | 0.159 | **no (sign), below** |

No form of the guard becomes the card's own zero-times-anything multiply (`FMUL.DNZ`): none runs at the plain speed.

**The `+ 0` of `fma(a, b, +0)` is dropped by the driver**, under `precise` too (the DXIL holds `FMad(a, b, 0.0)`): the
card gives -0 for `a = -0, b = 3` and for `-3 * +0`. It was built into the translator (constant factor or both proven
finite: one instruction; one proven finite: select and fma) and checked on the card case by case against the console's
rule: 16 of 256 inputs gave -0 for +0. So it runs at the plain speed because it is the plain multiply. Taken out. Any
argument that leans on "add +0 to lose the sign" is void on this driver.

## What is exact, and what it is worth

Shares of the guard's operations, each program weighted by its time in the frame. The milliseconds are that share of
the whole guard's 0.9 to 1.7: an estimate, since what a site costs depends on whether the driver can fuse it with an add.

- **A value by itself** (67,044 guards): x*x is +0 wherever x is zero, so no guard. It stays behind `VICTORY_SELF_MUL`, off: exact
  (two sessions, picture and written textures the same) and flat, and turning it on changes 942 of the 1,359 programs, whose
  pipelines every player would compile anew. The form without the switch is commit `6039d9c5f`, not merged.
- **A positive constant times a value that is never -0** (from an integer, an absolute value, a square), or whose
  product only goes to a comparison or to an add of such a value: the plain product is exact. 8.6 %, 0.08 to 0.15 ms.
  Needs a sign proof that also holds under denormal flush. Not built.
- **A +0 the driver cannot see** (a host word in the root signature) would let `fma` stand for every constant, every
  both-finite site and, with a select, every one-finite site: 22 % in all (the 8.6 % among them), 0.2 to 0.4 ms, at the
  price of a root constant in every program. **This reaches the 0.3 ms bar at the upper end of the bound.** Not built,
  not tried. (24/12: such a zero needs no root constant, and is built for listed programs: [fog-mul](findings-fog-mul-2026-12-24.md).)
- **A proof that factors are finite** is rare: 4 % of the two-test guards have both factors proven, 18 % one (forward
  analysis over the DXIL: conversions, saturate, fract, sine, bounded sums and products). The leaves of what is not
  proven are buffer loads, `rsqrt`, divisions and samples, about which nothing is known at translation. With one finite
  factor, none of the forms tried that keeps the sign of a zero is cheaper (above).

So the value by itself is the only exact cut built, and it is flat. Of the routes sized here the hidden `+0` could
clear 0.3 ms, and only if the guard is worth what the second session read (so could the NaN property counted at the end
of the next section, which is not shown on the card). The guard stays.

## Whether anything sees the sign of a zero: counted, not built

The sign matters only where a finite factor already allows a cut: a constant or two finite factors (the plain
product), one finite factor (one test, on that factor, for two). Two unknown factors keep the guard whatever is
seen: 0 times infinity.

`sign.py` follows it backward over the emitted DXIL of the same 1,359 programs: every operand of every instruction;
a value's zero sign is unseen when every use hides it or hands it to a result whose own is unseen; an instruction
with no rule sees it.

- Hides: a compare; a conversion to integer; abs, cos, exp; a value times itself; the next legacy multiply (its
  test makes the zero +0, or its guard goes only because its own result's sign is unseen); an add or subtraction
  whose other side is proven, forward and with denormals counted as flushed, never to be the zero that would
  matter; a mask that drops bit 31.
- Passes on: phis, selects, bitcasts and integer bit operations (the two values differ in bit 31 alone),
  products, the dividend, sin, sqrt, rounding, min and max, fused multiply-add, lane reads.
- Sees: stores and exports, a divisor, rsqrt, log, integer compares and right shifts, sample coordinates.

Two rule sets bracket it: strict (a loop starts as seen) and generous (a loop starts as unseen; saturate, frc
and sample operands hide; an add hides where either side is never -0).

| guard | sites | unseen, strict / generous | share of the guard's operations, strict / generous / were no sign ever seen |
|---|---|---|---|
| a constant factor | 114,361 | 92,662 / 101,451 | 12.3 / 13.0 / 15.1 % |
| two finite factors | 22,992 | 19,379 / 20,696 | 1.5 / 1.6 / 2.7 % |
| one finite factor | 105,157 | 74,308 / 86,811 | 1.8 / 2.8 / 3.9 % |
| all that could change | 242,510 | 186,349 / 208,958 | **15.7 / 17.4 / 21.6 %** |

So the sign is mostly unseen (of the 455,119 guards of two unknown factors too: 311,600 strict), and it buys
little, because the finiteness proofs are the limit. 3.1 points of the 15.7 need no look ahead (a positive
constant times a value never -0, two factors never negative).

**Predicted, share times the bound's 0.9 to 1.7 ms (the middle in brackets): strict 0.14 to 0.27 (0.20),
generous 0.16 to 0.30 (0.23), every site the finiteness proofs allow, as if no sign were ever seen, 0.19 to 0.37
(0.28).** The sign route alone is under the 0.3 ms bar at the middle, and the strict set over the whole bound: not
built. The ceiling is not under the bar over the whole bound, so the hidden `+0` stays as the section above words
it. Nothing changed in the translator, nothing run on the card.

Other weightings. Each program's share times its own measured difference (guarded less plain) instead of its
time: 0.16 strict, 0.17 generous, 0.21 with no sign seen (the compute program that holds 0.4 of the 1.1 ms has 10
to 12 % of its guard operations to give, 16.5 % at most). Those differences are from the session that read 1.1 ms,
so they do not test the upper end of the bound. Of the guard that is left since a value by itself lost it, the
shares are 1/0.953 as large: 0.15 to 0.28 (0.21), strict.

Counted beside it, a NaN that nothing sees: where every use gives for NaN or -0 what it gives for +0 (saturate,
a compare that both fail, max with a constant not below 0), the guard could go whole with two unknown factors: 29,657
of 455,119, 3.8 % of the guard's operations (0.4 more among the one-finite ones). With the strict sign that is
19.9 %, 0.18 to 0.34 ms (0.26); with the generous 21.6 %, 0.19 to 0.37 (0.28): under the bar at the middle, over it
at the upper end of the bound. It would need `saturate(NaN) = 0` shown on the card first.

## The RDNA form is not exact in the sign

On AMD hosts `legacy_mul` writes the form of `rdna::LEGACY`: the plain product where both factors are bounded or one is
a finite constant that is not zero, one test where one factor is bounded. A zero there may have the other sign, as the
switch's own text and its card test say: `(-0) * 3` gives -0 where the console has +0. It is older than this change, no
NVIDIA host takes it, and it was not changed.

## Check of the change

The one change (a value by itself, unguarded): 942 of the 1,359 programs differ, 628 KB smaller in all. Replay
against the guarded translations of the same executable: picture the same bytes (eda640584636663a), all 526 textures the
frame's shaders write the same beyond what varies from run to run by itself (69 do), 22.00 against 21.99 ms (flat, as
predicted). The review's two rounds read the same: 21.87 / 21.70 guarded, 21.97 / 21.82 ms. `victory-shader`'s library
tests pass (552, 14 ignored).

## The offline analysis

The guard counts, the finiteness proofs and the shares come from scripts over the guarded set's DXIL text, saved in
`D:\VIctory-data\tools\xl-mul-probe\offline` (`run.sh`; `weights.json` holds the program times). Run again from there on
the same set they gave the same counts and shares. `sign.py` there is the flow of the sign above, `sign_check.py` its
rules on 25 made-up functions. The NVIDIA table is the microbench in the folder above it.

## Also seen

`pass.py ab` in its one-load form (rewritten by another session that afternoon) reads 189 ms a title frame with two sets
of all 1,359 programs where one set a process reads 22: use one process a set for whole-frame sets.
