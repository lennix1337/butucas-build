# The indirect light in the turning view (claude/probes, 24 December 2026)

**Corrected the same day** ([probe-life](findings-probe-life-2026-12-24.md)): the forced probes of this frame were mostly ours, constants read a frame early. Without that fault the two shading programs run on about a quarter to a half of these groups.

Replay only (RTX 4070 SUPER, driver as in the lab), no game run, nothing built in the tree. The frame is the turning one with
rays (`rec\turn-card3-1120`, [turn-proof](findings-turn-proof-2026-12-24.md)); the live figures are those of the same view
([run-card](findings-run-card-2026-12-24.md)). Scripts, shader sets, stamps and the key that says which program each letter
is: outside Git (`D:\VIctory-data\pc-game\probes`).

**The answer.** Of the 2.3 ms more than the old frame, 1.9 ms are two programs that shade what the probe rays hit: A, the
world probe cache (2 dispatches, 1.1 ms), and B, the hit shading of a second probe set (2 dispatches, 0.85 ms). In the old
frame (rays off) A has no group to run and B a few hundred, so this is work that exists with ray hits (inferred from those
counts: no rays-off arm of this view was run, and how much of it depends on the view was not measured). What is ours inside
them is the zero guard of the console's multiply (some 0.5 ms, no exact way out found) and A's console wave run as two host
waves (0.35 ms in one start of an inexact form; only that form gets it). No fault of ours in the dispatching was found.
**No exact cut was found, so none was built.**

## Which commands, and how much work

ms of card a title frame, medians of the last 4 of 5 loops. "Alone": a wait after every compute dispatch.

| | what it does | threads a frame (first, second) | in place | alone | live | old frame |
|---|---|---|---:|---:|---:|---:|
| A | shades the world cache's ray hits, console wave of 64 | 204,224 and 135,232 | 1.118 | 1.101 | 1.047 | 0.003 |
| B | shades the second set's ray hits, console wave of 32 | 195,584 and 205,056 | 0.852 | 0.813 | 0.631 | 0.044 |
| C | turns A's probes' rays into their stored light | as A | 0.092 | 0.093 | 0.094 | 0.002 |
| D | B's spatial filter | as B | 0.084 | 0.082 | 0.072 | 0.016 |
| E, G | screen probes: filter, inject | 235,520 each | 0.084, 0.055 | 0.081, 0.054 | 0.117, 0.080 | 0.066, 0.037 |
| F | B's check of a few hits | 3,392 and 3,328 | 0.061 | 0.062 | 0.086 | 0.030 |
| H, I | A's spatial filter (3 dispatches), B's integration | 3 x 718 and 708 groups; 764 and 801 groups | 0.046, 0.034 | 0.047, 0.035 | 0.060, 0.042 | 0.015, 0.023 |
| all of the pass | | | 2.81 | | 2.75 | 0.47 |

- A and C run the same count of groups of 64: **3,191 probes in one frame, 2,113 in the next, 64 rays each** (one group a
  probe: inferred from the counts). B runs 6,112 and 6,408 groups of 32. How A's probes are chosen is under "Renewal".
- The old frame, counted the same way (`--args-census`): A and C 0 groups in all 4 executions, B 248 and 200 groups.
- Live and replay differ in B and in the command counts: another heading (inferred).
- A and B take the same time alone and in place: each is one long dispatch, and waits between tiny ones are not the cause.
- Everything A binds is card memory (`--flow`): nothing is read across the bus.

## What was tried on the two shading programs

Each set is the recorded programs with A, B or F translated again (the control, the same switches, gives the recorded bytes).

| set | A | B | verdict |
|---|---:|---:|---|
| recorded (five process starts) | 1.107 to 1.129 | 0.852 to 0.866 | |
| multiply with no zero guard (three starts) | 0.886 to 0.892 | 0.599 to 0.612 | **not exact**: a bound, -0.23 and -0.25 ms; the card's time of the guard |
| `VICTORY_LEGACY_MUL_PROVEN=1` | same bytes | same bytes | proves nothing in them: their factors come from buffers |
| the guard as the minimum of the absolute values; as two nested selects; as two selected operands (DXVK's) | 1.154, 1.215, 1.181 | 0.909, 0.932, 0.936 | slower: the driver knows none, as [claude/fmz](tried.md) found on a bench |
| A with each half wave on its own (`VICTORY_WAVE_WIDE=0`, one start) | 0.773 | | **inexact**: 0.35 ms less. It changes what each half computes, so it is not a bound on what the exchange between the halves costs |
| `VICTORY_FIRSTLANE_FUSE=1` + `VICTORY_WAVE_BARRIER_CUT=1` (139 group barriers to 104) | 1.117 | | 0: the barriers in the text are not the cost |
| A without the deep skips (alone; `VICTORY_WAVE_DEEP_SKIPS=0`) | 1.079 | | -0.02 of one start: noise |
| A in the paired form (`VICTORY_PAIRED_LANES=1`) | 2.857 | | 2.5 times slower |
| the waterfall proof that asks without the block's reach ([waterfall](findings-waterfall-2026-12-22.md), saved patch) | same bytes | same bytes | proves none of their loops |

Why the two half waves cost: A is a console wave of 64 with 20 branches the whole console wave takes together; the halves
meet at group barriers inside its light loops, and both walk loops over what either half holds. An exact form that gets the
0.35 back was not found.

## Renewal: rationed each frame, forced entries first

Read in the world cache's schedule and table-update programs (translated from the capture), in its constants, lists and
counters (dumped from replays of the first frame) and in the title's job that fills them (decompiler; the addresses are in
the research notes outside Git).

**What is shaded.** The schedule program does not take every request. The frame has two request lists, of 13,651 and 13,644
entries (a few differ from one replay to the next), each sorted by the top byte of its words (no step down in either). From
each it takes the last 256 (the budget, a root constant), and before those only the entries whose top byte is 255 (or that
have a flag bit, which none had). The others go to a copy list and are not shaded (inferred: they keep their old light). In
this frame each list held 2,741 entries at 255 and the schedule put 2,741 probes in: the 256 of the budget were among them,
and the 798 and 794 entries at 254 waited. A shades the second list: the schedule's 2,741 and 450 to 480 appended to it later
in the frame (3,191 groups; 3,223 in the replay whose counters were read). In the second frame A runs 2,113 groups, so fewer
were forced there (inferred; its lists were not dumped).

**The byte.** The table update writes it. 255 is forced: the entry is new, or inside a box read from a buffer, or a flag of
it changed (which of these make up the 2,741 was not measured). Otherwise it comes from the entry's age, up to 254: nothing
until an age of 64, then rising to the full value at 255, with 0 to 3 added as a dither. The age grows by 1 to 4 at each
update (one update a frame), weighted by two measures the entry carries.

**The title's job.** The age of 64, the step of 4 and the budget of 256 are named settings with those values in the image.
The budget is the setting times a value of the scene (1.0 here) under a switch of the title, and unlimited with the switch
off. No term for frame time was seen where the job fills these; what writes the scene value was not traced. The second probe
set's schedule program has the same rule and budgets of 256 (program, root constants and job read; its lists not dumped).

So the age and the budget count frames, and the forced entries follow what is flagged, with no ceiling. Whether a second at
38 frames renews more light than one at 30 was not measured.

**An option, not built and not sized:** hold the renewal to the console's 30 a second by time, never fewer. The budget and
the age step are the title's own numbers, but in this frame the budget bought no shading. For the forced entries no number to
turn was seen: holding them means leaving the cache's work out of some frames, and a new or changed entry would then be lit a
frame later. What that saves depends on how many entries are forced a second at each frame rate, which is not known.

## Seen on the way: C is translated inexactly

C sums over its console wave, and the translator gives it "local waves (APPROXIMATE, any mask)": each half of 32 lanes its
own answers. The recorded frame holds that form. The exact one with wave-wide branches translates (`VICTORY_WAVE_WIDE=1`)
and costs 0.097 against 0.091 ms (one start). Whether the light differs was **not measured**: the atlas C writes differs
between two identical replays (2,020,254 of 3,276,800 texels). Not turned on: the wide form lost the card once, with two
other programs (the note at `VICTORY_WAVE_WIDE` in `emit/mod.rs`).
