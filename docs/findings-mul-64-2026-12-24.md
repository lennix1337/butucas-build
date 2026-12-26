# The multiply guard in the paired programs, what holds the rest, and a clamp rule taken out (24 December 2026)

RTX 4070 SUPER, the recorded street frame (`r1219b`, two title frames), replay only, no game run. Follows
[the proof over all programs](findings-mul-wide-2026-12-24.md). "Test" is one `== 0` comparison of a guard; "whole guard" is a
guard with no test left.

## The answer

- **The paired programs are a gap, and too small to close.** 16 programs of the frame take the paired form. Their guards read
  as guards (the earlier page's "4 of 776" is wrong), but in the one program looked at in both forms the proof takes away
  less than half as much paired as split (below, with the cause). They hold 0.7 % of the frame's guards, 2 % weighted by
  their pipelines' time per instruction (5 % as time times guards): following them is worth about 0.01 ms (estimate). No
  rule was built.
- **The pass had a fault, found by a review and mended:** a sum, minimum or maximum over the lanes of a value's bits was
  taken to carry a zero's sign (below). No translation of this frame changes.
- **One rule was built, timed and taken out:** a product that only a saturate uses, with no test. It gave -0.315 and -0.369 ms
  (exact form, two sessions of eight starts) against -0.240 and -0.224 for the pass as it was, but **a texture that the guard
  always writes the same way differed, and one more lay outside the guard's own spread** (12 runs a side). The values are
  right; the driver compiles the bare `saturate(a * b)` otherwise (below).
- **So the exact form stays off.** It reads -0.23 ms in these 16 starts (-0.26 in the eight of the earlier page), under the
  0.3 ms set for it to go on by default.
- **The property test now runs every rule that lets a test go,** on a wave of four lanes, through branches and loops.

## The fault: a reduction of integers over the lanes

The walk that asks who sees a zero's sign took every `waveActiveOp` as carrying it: right for a float sum, product, minimum
or maximum. Of integers bit 31 is a bit of the number: `umax`, `umin`, `imin`, `imax` and the sum answer otherwise for
0x80000000 than for 0. With a product's bits in such a reduction and a float comparison after it, the pass took the whole
guard out, and -0 in place of the guard's +0 turned the comparison. Integer reductions are now "seen".

4 programs of the frame have the shape (5 reductions of integers over a value that comes from a legacy product, by a walk
over the listings). Their guards keep both tests, the factors being loads, so nothing they write changed: the frame's 1,628
programs translated by the pass before and after the mend are byte for byte the same, with the proof off, on, and on beside
the trust list.

## The guard in a paired program

The pass makes every instruction once for each half of the console wave, bank 0 first, so each half has its own
`select(a == 0 || b == 0, +0, a * b)`: twice the guards, on their own factors. What the proof takes of them, in the one
program looked at before (census build, not committed):

| tests gone | split form | paired form, a console half |
|---|---:|---:|
| the pass as it is | 383 of 1,338 (28.6 %) | 163 (12.2 %) |
| the arm a masked lane keeps left out | 524 (39.2 %) | 333 (24.9 %) |
| that arm and the `undef` edges of joins left out | 524 (39.2 %) | 507 (37.9 %) |

**The cause.** Where both halves run a region together, a lane outside a lane branch or a loop is masked, not branched away
(`bitcode/paired/joint.rs`): a register written there is `select(mask, new, old)`, and what is read after it may be the old
value, which is whatever the same console register held before, integer address arithmetic of the loop's body among it. The
proof joins both arms. In the listings, 1,040 of the paired form's 3,096 factors (33.6 %) can be an integer operation's
result through joins, selects and bitcasts, against 128 of 1,552 (8.2 %) split; with the old arm left out 2.1 % and 2.3 %.
A region that both halves run together also leaves its values through joins with an `undef` edge (4,346 of that program's
5,158 joins; the split form has none), which the proof takes as anything. Both have to go before the forms prove alike: the
`undef` edges alone give next to nothing. Which of the selects are the console's EXEC and which the pass's own was not told
apart.

**What it is worth.** The two rows that leave something out are **not exact**: they drop the false arm of every select that is
not a guard, a real choice between two values among them. So they are upper bounds. An exact rule would have to show that the
old value is read only by lanes whose result is thrown away (the mask of the write against the mask of the use). The same
two, over all the frame's programs, take the time-weighted tests gone from 19.2 % to 23.9 % at most (about +0.06 ms, an
estimate), and the paired programs' share of that is about 0.01 ms. Not built.

## The clamp rule, and why it is out

The rule: where every use of the guard's select is a saturate (the console's clamp modifier on a legacy multiply) and the
sign is settled, no test is needed whatever the other factor is: 0 times infinity gives NaN, and the saturate of NaN is +0,
as of the guard's +0. Weighted tests gone went from 19.0 % to 23.1 %, all of it from products whose use is the saturate
itself (through compares 0.1 %, through minimum and maximum nothing).

What the frame showed (12 runs a side, the reference with 6 control runs): of 526 textures, 1 that is stable in the
reference differed and 1 more was further off than twice the reference's own spread; 2 of 1,445 buffers differed in one run
each (gone with the rule; not looked into). Then, one program at a time:

- One program writes the stable texture. The rule took tests from 12 of its sites. Taken one at a time (one start each),
  **one site alone** gives both textures' difference and the others give the guard's bytes. Its factors: a select of a
  register and a select of a reciprocal; its saturate goes on into a maximum.
- With that site's guard kept and any NaN product turned into 0.5, the textures are the guard's: **no NaN product occurs
  there.** With its guard's meaning gone but a select the driver cannot fold left between the product and the saturate, they
  are the guard's too. So the values are equal, and what differs is the code the driver makes when nothing stands between.
- Small constructed programs do not show it: clamped products of 0 and infinity and of NaN give the guard's bits, also
  through maximum, minimum and add, and 600 products with a reciprocal give the same bits with and without the guard.

The same kind of thing took the `mad(a, b, z)` form out before. **A rule that leaves a guard out changes the driver's code
where it stands, so an exact rule in IEEE is still to be checked against the frame's textures.** Sets and the per-site build
(a census switch, not committed) are outside Git.

## What holds the rest

Counted over the frame's programs by a census build (not committed): each source assumed finite in turn on top of the pass
as it is (19.0 % of the time-weighted tests gone). The last column takes 0.23 ms for those 19.0 %, so it is an estimate; for
the clamp rule it said +0.05 where +0.08 to +0.15 was timed.

| assumed on top | weighted tests gone | estimate, ms | does the translator know it |
|---|---:|---:|---|
| every buffer load finite | +12.8 points | +0.15 | **no**: the title's data. Constant buffers are raw loads like the rest; integers converted to float are already proven finite |
| every texture load finite | +4.3 points | +0.05 at most | **no**: the format is in the descriptor the program reads at run time, and the same program may get another. UNORM, SNORM and integer formats cannot carry infinity or NaN; `R11G11B10_FLOAT` carries +inf and NaN, `RGBA16F` both infinities and NaN |
| all loads finite | +22.9 points | +0.28 | no |
| quotients finite | +3.1 points | +0.04 | no: the divisor may be 0 |
| the clamp rule above | +4.1 points | (timed: +0.08 to +0.15) | yes, and the driver breaks it |
| sample coordinates, LOD, bias and compare reference hide a zero's sign | +0.7 points | +0.01 | by the hardware's conversion rules, not checked on the card. Not built |
| vertex and stage inputs, half floats, group memory finite | +0.4 to +0.7 points each | +0.01 | no |
| bounds of `max(min(x, hi), lo)` kept; loops widened at joins only, in steps; `undef` edges; lane reads | 0 to 0.1 points each | 0 | yes, and they free nothing |
| the arm a masked lane keeps and the `undef` edges ([above](#the-guard-in-a-paired-program)) | +4.7 points at most (counted on 19.2 %) | +0.06 at most | only where the write's mask is followed to the value's uses. Not built |
| everything finite | +26.8 points | | |
| everything finite and no sign ever seen | +43.9 points | | |

Of all the frame's time-weighted tests 81 % stay. A buffer load is among the factor's sources in 62 %, a texture in 34 %, a
value carried round a join or loop in 31 % (a test counts for each source it has); a buffer load alone 24 %, a texture alone
6 %. **What is left rests on data the translator does not have.** No rule is left that is exact, known to the translator and
worth 0.1 ms.

## The property test

The test builds branches and counted loops (up to 40 rounds, one inside another) with joins, carried values and plain
recurrences, walks them on a wave of four lanes (the lanes branch together, as lane 0 does) on the card's freedoms, and holds
every value, each time it is computed on a lane, against its class; then the stored bits of the pass's program against the
guard's. It makes what lets a test go: arithmetic, the unary operations with derivatives, minimum, maximum, multiply-add, dot
products of 2, 3 and 4, conversions from and to integers (bools and half words too), integer operations on bits, half floats
(in a trusted program both halves of a loaded word are finite), loads of every kind (scalar, a part of a struct, group memory,
a stage input), lane and quad reads, sums, products, minima and maxima over the lanes of floats and of bits, thread and lane
numbers, the tests for infinities and NaNs. Not made: what the proof answers "seen" and "anything" to without a rule of its
own (integer division, integer minimum, maximum and multiply-add, bit counts, ballots, atomics, writes other than a stage
output) and the watch's gates (diagnostics only).

20,000 programs, 16 sets of values each on 4 lanes, about 95 s. Broken on purpose, one rule at a time, it fails each time: a
reduction of integers hidden again (the fault above), a join that takes only one way, a changed value not asked again, either
bound of the widening, and the rules for widened bools, shifts by 0, half floats without trust, packing to 16 bits, lane
numbers, lane reads, float reductions, derivatives, dot products, narrow conversions and multiply-adds. The version before
made none of the integer reductions and ran one lane, which is why it did not find the fault.

## The first preload

The mend is in the translator's source, so every translation is made anew once; the DXIL of this frame is the same, so no
pipeline compiles anew for it. With `VICTORY_LEGACY_MUL_PROVEN=1` the DXIL of 1,154 of the
frame's 1,628 programs differs and the driver compiles their pipelines anew: 212 s for the compute ones and 26 s for the
graphics ones in the replay ([before](findings-mul-wide-2026-12-24.md)). The set with the clamp rule (1,157 programs, 777 of
them unlike the pass as it is) took 329 s to warm. Both with other agents at work on the PC; the game's preload holds more
pipelines than the frame: not measured.

## Not measured, not known

- The game. No run was made.
- Another scene: textures equal in this frame is what the pass as it is was checked by, too.
- What the driver does to the bare saturate at that site: its code cannot be read with what is installed here.

Sets, scripts and logs, outside Git: `D:\VIctory-data\pc-game\mul-64`.
