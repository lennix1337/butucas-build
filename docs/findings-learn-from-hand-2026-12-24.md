# What the hand-written programs do not do that ours do (24/12, claude/learn-from-hand)

Another fork has 174 programs written by hand ([findings-tq-shaders](findings-tq-shaders-2026-12-24.md); GPL-3.0, read as data).
The ten dearest programs of the turning view that have such a form were held against our translation of the same program,
mechanical part only: not an algorithm changed. **No new exact general rule with a ceiling over 0.3 ms of card was found.
Nothing built, no code changed.** One form is over that line on a share ceiling. It is an old candidate (`VICTORY_NV_FLOAT`,
judged not worth building), it is not exact by D3D's rules, and only the card can judge it.

Method: a text scan of the translations on disk (DXIL listings of the lab's player switches, made 24/12) and of the hand
sources; card time by program from the live stamps of the turning view (card2-1116, 28 whole frames). No build, no replay, no
card, no game: the PC was in use. Which program is which, the scripts and the full counts are outside Git.

## The ten

Sun shadow cascade tiles (0.77 ms), a fog gather (0.73), screen-probe lighting (0.38), an irradiance-cache gather with ray queries
(0.19), and six pixel programs of the geometry buffer. The pixel programs' pipelines cost 0.21 to 0.44 ms each, most of it their
mesh half, which has no hand form.

## What the hand forms leave out

| Kind | Ours, the ten / the 40 dearest | Verdict |
|---|---|---|
| Group meetings of a console wave of 64 run as two host waves (cascades) | 115 barriers in the text; the hand form 14 | not the cost where it was measured: 139 to 104 barriers was 0 ([probes](findings-probes-2026-12-24.md)); the cascades themselves not measured |
| Table-list and view-shift reads made again; raw loads repeated | 2,375 / 11,406 raw loads, of them repeats on every path 355 in the 40 | rejected before: the driver joins neighbours, repeats cost compute nothing ([loads](findings-loads-2026-12-22.md)); a read ahead of its branch is not safe |
| Descriptor handles (`add`, shift, `umin`, handle) | 647 / 2,517 handles | a repeat is the same list read again: as above |
| Upper bounds on heap indices and view-shift slots (`umin`) that a shift or a mask already keeps | 865 / 2,456 `umin`s (0.5 to 0.7 % of instructions) | integer arithmetic on values alike for the wave; no measured cost; not exact without the range proof |
| The legacy multiply's zero test where an operand cannot be zero | 3,685 / 21,062 tests | the largest kind (16.7 % of the 40's instructions). The exact pass is already built and off (`VICTORY_LEGACY_MUL_PROVEN`, -0.26 ms in the street replay, [mul-wide](findings-mul-wide-2026-12-24.md)); no further exact rule worth 0.1 ms ([mul-64](findings-mul-64-2026-12-24.md)) |
| The zero-sign select of `min` and `max` | live: 349 / 1,667; constant side: 196 / 567 | constant side: the driver can see it (inferred). Live: see below |
| Lane selects whose old value nothing can see (predication as per-lane `if` in the hand forms) | 3,257 / 7,499 selects | exact rule already written and off (`VICTORY_SHADER_HOT=32`, `opt::GUARDS`). Run live on 30/11: no gain, stayed off ([findings](findings.md), "GUARDS32 with a prepared cache") |
| The other selects: a register write under a lane mask whose old value is still read, the title's own conditional moves, loop state | all selects but the multiply's are 19,224 / 52,888, the two rows of selects included | **not sized**. A per-lane `if` around pure writes would keep the values, but it changes the program's shape and the driver chooses between branch and select itself. In the cascade program 7,964 of the 10,365 are of integer registers, the sampled ones lane-masked writes; a count of 4/12 put lane writes at 1.0 to 1.4 % of all instructions ([tried](tried.md)) |
| Wave reads: first-lane reads of values each lane has itself | 200 / 1,564 wave operations | 0.3 % of instructions. The hand forms keep wave and quad reads too; their source calls (a vector in one) do not compare with our scalar calls |
| Quad reads for derivatives; the quad's kill emulation | 194 / 336 quad reads | a native derivative is not the same bits (D3D lets the coarse form choose its row): not exact |
| Half packs and unpacks | 636 / 2,786 | they are the console's rounding: taking them out changes values. A hand pixel form does |
| Attributes interpolated by hand from the three vertices | terrain pixel forms | hardware interpolation is not the same bits: not exact |
| Two console tile groups in one host group (screen-probe lighting) | the host halves the dispatch | not a translator rule; listed as not measured in [tq-card](findings-tq-card-2026-12-24.md) |
| Bitcasts, `extractvalue` | 24,537 / 84,467 | no card instruction |

## Ranked by share

A kind's part of a program's instructions times that program's live ms. It is a ceiling only if card time were all
instructions and a site ran as often as the mean instruction (not so in loops). The first column divides by all listing
lines, the second leaves out `bitcast` and `extractvalue` (18 % of the lines, no card instruction) and is the one to read.

| All 1,562 programs with a listing (22.8 of 24.5 named ms) | all lines | card lines |
|---|---:|---:|
| `min`/`max` select, every site between two values not both constant zero | 0.63 | 0.79 |
| of those, without the sites with a non-zero constant side (the driver folds them, inferred) | 0.50 | 0.63 |
| lane selects with a dead old value | 0.22 | 0.29 |

Over the 40 dearest (9.15 ms), all lines: multiply test 1.50; descriptor hops 0.33 and raw loads 0.26 (rejected);
`min`/`max` select 0.18; lane selects 0.14.

The one price measured for added instructions ([loads](findings-loads-2026-12-22.md)): 0.02 to 0.03 ms per 1,000 listing lines
across 17 dear programs, seen in graphics, **not in compute**. 0.46 of the 0.63 (all lines) and nearly all of the lane selects
are compute. The project's standing reading is that card time per program is memory latency and divergence more than
instruction count, so the real gain of any of these is expected far under its share.

## The form over the line, and why it is not written

`max_min` (`emit/lower/alu_helpers.rs`) writes `or`, `and`, compare, `and` or `or`, select behind each `min` and `max` of two
values: of two zeros D3D may return either, the console orders -0 below +0. The listings hold 84,619 such sequences (5
instructions a site in the figures above), 19,913 of them with a non-zero constant side. A shorter one against a constant zero
(some 17,300 sites) is not counted.

No exact proof takes enough of them out. Of the 84,619: the same operand twice 10,544 (the driver can see it), neither operand
can be -0 11,715, the sign never read on 11,206 (these overlap). Together at most 0.17 ms (all lines; about 0.22 of card
lines), of which only the last two are new work, and "cannot be -0" counted `saturate`, which D3D does not promise.

What is left is the form AMD hosts already get (`VICTORY_RDNA_FLOAT`, bit `MAX_MIN`): the host's own `min` and `max`. It was
proposed before for NVIDIA as `VICTORY_NV_FLOAT`, estimated at 0.05 to 0.15 ms and judged not worth building
([field-notes](field-notes.md)); [tried](tried.md) names it in its list of card ideas worth nothing. No NVIDIA card run of it
was found. On an RX 7900 XTX the bits `MAX_MIN`, `MED3` and `FRACT` together were 0.4 of 18.4 ms. It is exact on this card
only if every form the NVIDIA driver makes of `FMin`/`FMax` keeps -0 below +0 (a fold into a saturate, say). Not known.

Inputs, if it is taken up: NaN, the host operation returns the other operand in both forms (the select takes `r` unless both
operands' magnitude bits are 0); infinities and denormals, the select never takes them (their magnitude bits are not 0); lanes
that are off compute nothing that is read in either form. Only the four pairs of signed zeros differ.

## To measure when the PC is free

Low priority: none of these is expected to reach 0.3 ms. Street frame, `lab\pass` (one command after another; the first two
translate every program):

```
python D:/VIctory-data/lab/pass/pass.py rtr lfh-base -w D:/VIctory-data/worktrees/learn-from-hand
python D:/VIctory-data/lab/pass/pass.py rtr lfh-minmax VICTORY_HOST_RDNA=1 VICTORY_RDNA_FLOAT=1 -w D:/VIctory-data/worktrees/learn-from-hand
python D:/VIctory-data/lab/pass/pass.py ab lfh-minmax lfh-base lfh-minmax -B -m
```

`VICTORY_HOST_RDNA=1` also turns the multiply's `PROVEN` and `TRUST` rewrites off (`emit/shader.rs`): keep them unset in both
sets, or the two differ by more than `min`/`max`. The comparison is of the textures written, not of the buffers. A difference
says no; equal textures still want a hardware test of the four zero pairs, with constants and with loaded values, alone and
under a saturate. The lane selects: `pass.py rtr lfh-guards VICTORY_SHADER_HOT=32 -w <worktree>`, then `ab` against `lfh-base`.

The meetings of the two host waves in the sun cascade program alone (its hash is in the note outside Git): copy the folder
`sets/lfh-base` to `sets/lfh-fuse`, then `pass.py rtr lfh-fuse VICTORY_FIRSTLANE_FUSE=1 VICTORY_WAVE_BARRIER_CUT=1 <hash> -w
<worktree>` and `ab lfh-fuse lfh-base lfh-fuse -B -m`. A new `sets/lfh-fuse` without the copy would take the other programs
from `sets/player`, another translator's.

## Not measured

Any card time here. The registers of either form (D3D12 gives none). The turning frame for any of the sets.
