# The plain multiply only where the count never met 0 times infinity (24 December 2026)

RTX 4070 SUPER, the recorded turning frame with rays (`turn-card3-1120`, two title frames) and the recorded street frame
(`r1219b`), replay only, no game run. Times are ms of card a title frame, three process starts, every arm in turn from one
load (`VICTORY_REPLAY_SETS`, 24 loops an arm); the difference from the guard everywhere is the mean, with the lowest and
highest start. Eight starts were not run: the form is not turned on.

## The answer

- **The list does not hold from one frame to another. Not to be turned on.** 95 programs that met no case in the street
  frame were counted again in the turning frame; **6 met 0 times infinity** (1.17 of their 7.19 ms of card). Of 9 that
  had not run their multiply there and ran it now, 3 met it (1.75 ms). The dearest compute program of the turning frame
  that was clean before (0.87 ms) met it 4,110 times. A third scene would strike off more (inferred). These turning
  counts come from a replay that does not repeat itself (below); the form is not exact whatever they say.
- What it would give on the turning frame: **-0.61** (625 programs listed). Plain in every program, for scale: -1.82.
- With the exact proof for every program not listed: -0.89.

| turning frame, against the guard everywhere | ms a title frame |
|---|---:|
| the listed programs: compute with the hidden +0, graphics plain | **-0.61 (-0.64 to -0.59)** |
| the listed compute programs alone | -0.27 (-0.29 to -0.23) |
| the listed, and the exact proof (`VICTORY_LEGACY_MUL_PROVEN`) in all others | -0.89 (-0.90 to -0.87) |
| plain `a*b` in every program (not exact) | -1.82 (-1.84 to -1.80) |

The guard everywhere read 24.58. Written textures were **not compared**, and the presented picture of this capture checks
nothing ([turn-proof](findings-turn-proof-2026-12-24.md)).

The street frame, with the same list (guard everywhere 20.81; this is the frame whose own count made most of the list, so
it says nothing about safety; the exact proof in the rest was not timed there):

| street frame, against the guard everywhere | ms a title frame |
|---|---:|
| the listed programs | **-0.61 (-0.62 to -0.60)** |
| the listed compute programs alone | -0.31 (-0.33 to -0.28) |
| plain `a*b` in every program (not exact) | -1.93 (-1.95 to -1.91) |

## The list

Listed: a program that ran a legacy multiply in a counted frame and met 0 times infinity or NaN in neither, less the
nine that the live watch of 3/12 and the reading of the lost plants name. 625 programs: 285 compute, 159 mesh, 151 pixel,
30 vertex. 579 of them drew or dispatched in the turning frame and hold 9.95 of the 18.78 ms of the programs there that
have a legacy multiply. Outside Git: `D:\VIctory-data\pc-game\mul-seen\listed.txt`.

**The count of the turning frame is partial.** 115 programs were counted, the dearest of those not already struck off:
9.78 of the 13.74 ms of candidates. The rest (time ran out: the card was held by others, and a counted replay of this
frame pages) keep what the street frame said; some of them will meet a case too.

| street frame said | turning frame says | programs | ms of the turning frame |
|---|---|---:|---:|
| ran, no case | no case | 89 | 6.02 |
| ran, no case | **met** | 6 | 1.17 |
| never ran it | no case | 6 | 0.31 |
| never ran it | **met** | 3 | 1.75 |
| never ran it | never ran it | 1 | 0.03 |
| not in the frame | no case | 8 | 0.38 |
| not in the frame | **met** | 2 | 0.12 |

The three dearest programs of the turning count that met it, one clean and two that had not run their multiply in the street
frame, met it in 4,110, 5 and 70 lanes: rare is enough.

### How far the turning hits can be trusted

Two identical replays of this capture differ in 127 of 532 textures ([turn-proof](findings-turn-proof-2026-12-24.md)).
The count is one process, the last of its two loops, and its raw dumps are deleted: no hit can be checked against a
second count, and any one program's hit may come from values the game never had. (The `NOT FAITHFUL` of the count run's
log names two textures of the swap chain's size only.) Two processes counted, keeping the hits both show, would settle
it: not run. What else speaks against a list made from what was seen:

- Live, 3/12: with the three programs the watch had named kept guarded and the image-only compute otherwise plain,
  plants vanished ([findings](findings.md), "cs-tex rejected"). Whether a NaN or the sign of a zero did it is not known.
- The street count itself: one program met the case in one of its three loops only.

The programs that only the reading of the lost plants names are struck off on suspicion: the five of them that ran in
the street count met no case there, so they are evidence neither way.

## What can go wrong in a scene not recorded

A listed program that meets 0 times infinity or NaN writes NaN where the console writes 0. In a graphics program a zero
may also take the other sign. On 3/12 the plain multiply made vegetation vanish for single frames (a NaN in a culling
input). The count and the watch both speak only of what ran.

## One guard at the source instead: rejected on paper

- The console's `1 / 0` is infinity, and only its multiply by 0 is special. The same value times a number that is not 0 is
  infinity on the console too. So no value put in its place at the division or the load keeps both, and any other reader
  of it (compare, min, a plain multiply, a store) sees the change.
- It is exact only where every reader is a legacy multiply whose other factor is 0 whenever the source is bad. Where the value is
  made from what a buffer holds, nothing at translation proves that: it rests on what the title put there.
- Where the values are made (street frame, [mul-count](findings-mul-count-2026-12-24.md)): 145 sites at `rcp` of a
  computed number, 61 at `rcp` of an integer byte of a raw buffer, 88 at `rsqrt` of a zero vector.
- At `normalize(0)` the other factor is the vector itself, so the program's own code shows it. What still breaks
  exactness there: a `dot(v,v)` that underflows to 0 with `v` not 0, the sign of the zero, and any other reader of the
  value.
- Not looked at: two copies of a program's body, chosen by one test of a wave that all its sources are finite.

The three dearest programs (by card time) of the turning count that met the case, read statically in the street frame's listings (the
same programs): a walk back from both factors of every legacy multiply to where a value is made or enters. It follows
every path and every loop's join, so it says what **can** reach a factor, not what did. Which operation made the turning
frame's infinity or NaN is **not traced** (it takes a birth replay, on the card).

| program | ms, turning | lanes met | legacy multiplies | reached by a division, root, `log` or `exp` | by loads, constants, interpolants only | finite by their sources | `rcp`, `rsqrt`, `sqrt`, `log`, `exp` in it | loads |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| first | 1.12 | 5 | 2,578 | 2,234 | 272 | 72 | 532 | 1,282 |
| second | 0.87 | 4,110 | 2,984 | 2,511 | 381 | 92 | 694 | 1,468 |
| third | 0.60 | 70 | 773 | 571 | 158 | 44 | 162 | 1,114 |

So in none of them is there one source to guard: each has hundreds of operations that can make the value and over a
thousand loads.

## What was built

The code is on branch `claude/mul-seen` alone and is **not for merging**: the form is rejected and gains nothing, and any
change of `victory-shader` makes every translation anew. This page and its line in `tried.md` merge by themselves.

- `VICTORY_LEGACY_MUL_PROGRAMS` (off) takes `@<file>`: a list of hundreds does not fit a command line. Each program asks
  for itself, so a changed file makes anew only the programs whose answer changed. A file that cannot be read, or names
  nothing, is a `WARN` (`E-GPU-SHADER-CACHE-LEGACY-MUL-PROGRAMS`).
- Its graphics programs now get the plain product (the hidden +0 cost more than the guard there,
  [fog-mul](findings-fog-mul-2026-12-24.md)). Its compute programs are as before.
- The timed sets were put together from two translations. With the list in a file the switch makes the same bytes (checked
  on the street frame's 1,615 programs, with the list as it was before the turning count). With the switch unset, the guard's.
- One gap, on the safe side: a program translated while the file named nothing keeps its guard in the cache after the file
  is filled, until something else makes it anew.
- `VICTORY_REPLAY_SETTLE=0` (replay only): no wait for the driver's better code, for a run that counts and times nothing.

## The live check, if it is ever wanted

A diagnostics build of that branch with `VICTORY_LEGACY_MUL_PROGRAMS=@<list>` and `VICTORY_LEGACY_MUL_WATCH=1`: every listed program
keeps its guard and notes a NaN that the guard turned into 0. The log says every 10 s how many are listed, ran, and met
one, and names each. A `nan` line strikes a program off; no line clears one, and the sign of a zero is not looked at. One
game run cannot prove the list: one second frame already struck off 11 of 114 (one count, see above). Not run.

## Files, outside Git

`D:\VIctory-data\pc-game\mul-seen`: `listed.txt`, `turn-count.tsv` (a program a line), `weights.tsv` (card time by
program in the turning frame, from the replay's stamps), `sources.py` and `count_src.py` (the static reading, on
`pc-game\mul-count`'s listings), the scripts and logs.
