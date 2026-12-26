# Geometry groups that draw nothing (23/12, claude/empty-groups)

Replay only, frame `rec\r1219b\capture-1` (two title frames), RTX 4070 SUPER. Follows
[findings-geo-place-2026-12-23.md](findings-geo-place-2026-12-23.md) (mesh work in a compute pass, 1.25 ms).

## Verdict: rejected, no build on top of the compute form

Most of what the groups put out never reaches a pixel, but leaving it out buys little on this card. With the compute form
in place, not launching the groups and not putting out the primitives that are off the target, facing away or between the
pixel centres is worth 0.0 to 0.15 ms. Also leaving out what is behind the depth is worth 0.3 to 0.55 ms with the knowledge
taken as free; it is not free, and its textures are not proven equal. Nothing reaches 0.7 ms on top of the compute form,
so there is no brief for `claude/geo-build`: its build stays as it is.

All numbers are on `claude/card-floor` as of `34079a9ac` (23/12 11:43); later commits of that branch are not in them.

## What the groups put out (counted on the card)

Per title frame, all 181 mesh programs that take the compute form (170 of them draw in this frame; 3,019 draws with a
group, after the title's own culling on the card). The 14 dear programs ask 13,400 groups a frame (26,801 in the two
frames of the capture), all 181 ask 42,696. Every group declares 128 primitives.

**No group puts out nothing**: 0 of 42,696. A third have nothing left once the primitives off the target, facing away or
between the samples are gone; 59 % have nothing that passes the depth.

Of the primitives put out (index-equal slots not counted), in percent:

| pass | draws | groups | groups: nothing left | groups: nothing visible | primitives | off target | facing away | no sample, by box | no sample inside | behind the depth | visible | not classed |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| shadow cascades, depth only | 822 | 18,869 | 56.2 | 62.1 | 1,459,650 | 46.7 | 19.4 | 12.2 | 5.7 | 2.2 | 13.4 | 0.4 |
| main view, depth only | 223 | 3,963 | 10.3 | 12.9 | 383,400 | 7.0 | 42.1 | 22.2 | 6.0 | 0.0 | 22.5 | 0.3 |
| main view, 6 targets | 1,188 | 12,334 | 13.0 | 68.9 | 1,062,930 | 7.8 | 40.6 | 26.3 | 7.3 | 13.0 | 4.8 | 0.2 |
| main view, 3 targets | 392 | 5,076 | 8.4 | 59.9 | 226,138 | 14.1 | 3.2 | 6.7 | 8.8 | 44.3 | 22.8 | 0.1 |
| other targets | 251 | 1,620 | 55.2 | 76.9 | 161,022 | 35.5 | 22.8 | 32.9 | 3.0 | 2.8 | 2.9 | 0.0 |
| conservative raster (kept whole) | 142 | 833 | 0.0 | 0.0 | 106,624 | | | | | | | 100 |
| **all** | 3,019 | 42,696 | **32.6** | **58.6** | **3,399,766** | 25.9 | 27.1 | 18.0 | 6.1 | 8.1 | 11.4 | 3.4 |
| the 14 dear programs | 768 | 13,400 | 8.2 | 54.2 | 951,702 | 7.1 | 29.4 | 17.5 | 9.7 | 19.6 | 16.4 | 0.3 |
| the other programs | 2,251 | 29,295 | 43.8 | 60.6 | 2,448,063 | 33.2 | 26.2 | 18.2 | 4.7 | 3.6 | 9.5 | 4.6 |

- "Behind the depth" is against the depth at the start of the run of draws with no barrier, which is what a pass in front of
  the run could know. With runs joined (argument clamps moved in front) it is 7.0 % in place of 8.1 %. "Visible" does not
  count what draws of the same run hide, so fewer reach a pixel.
- "Not classed": crosses w = 0, conservative raster, or more than 64 samples on a side.

**Checked by a second route.**
- The classes of one main pass (515 draws, 5,981 groups, 765,568 slots) counted again on the processor in double precision
  from the buffer and depth the card read back: at least 29 primitives classed differently (the classes are compared draw
  by draw as totals). It applies the same rules again, so it checks the card's arithmetic and not the rules.
- The hardware's pipeline statistics, draw by draw (6,038 draws of the capture): with the draws as they are, mesh
  invocations are 32 × the groups and primitives 128 × the groups; with the list and the cull, 32 × the listed groups and
  the primitives the card's counters kept. No draw differs.
- Between runs the classes that do not ask the depth are the same to the primitive. Which group holds which instance is
  not (the title's culling appends in the order threads finish, inferred): the groups with nothing left move by 0.2 %.

## The price

Medians of three processes an arm, ms of card a title frame; each column of a table is one turn of the card. All indirect
executions made direct; argument clamps moved in front in every compute arm. "Left out" here is by the classes that do not
ask the depth: off the target, facing away, no sample by the box.

| arm | 14 programs | all 181 |
|---|---:|---:|
| the player's mesh form | 19.96 | 19.96 |
| compute form (`claude/geo-build`'s, with the clamps moved) | 18.79 | 19.07 |
| + a list made on the card, taking **every** group | 19.02 | 19.69 |
| + the list takes only groups with something to draw | 18.96 | 19.70 |
| + and only the primitives that are kept | 18.95 | 19.55 |

| what a step is worth | 14 programs | all 181 |
|---|---:|---:|
| the list step: its dispatch and indirect draw, **and** a classify dispatch a draw, **and** the thin-only program in place of the both-atom one | +0.23 | +0.62 |
| empty groups not launched | -0.06 | +0.01 |
| dead primitives left out, less what leaving them out costs (the compaction's writes, the thin program's extra branches) | -0.01 | -0.15 |

A second reading (claude/empty-groups' reader, other turns): the list step +0.18 and +0.75, the last two steps within 0.05
and 0.1 ms. The list step's parts were not timed one by one.

On the mesh form, without the compute pass's gain (the compute pass and the list run in both arms, the draws use the
program as it is), every group against only the groups with something to draw by the box classes:

| programs | groups empty | every group | non-empty only | worth |
|---|---:|---:|---:|---:|
| the 14 dear ones | 8.2 % | 22.14 | 21.70 | -0.44 |
| the 14, second reading | 8.2 % | 22.07 | 21.71 | -0.36 |
| all 181, second reading | 32.6 % | 24.00 | 23.56 | -0.44 |

That bounds "do not launch empty groups" by the box classes alone; knowing the counts takes the compute pass, and with it
the gain is already had.

- The two steps that decide are under 0.5 ms, so their size and sign are not proven; that they do not reach 0.7 ms is.
- The last process of the first "all 181" arms ran with other work on the PC (one arm read 23.46); the medians hold without it.
- The classify pass of these arms reads the outputs back from the buffer, a second dispatch a draw. A build would do it
  inside the compute program.
- Why so little (inferred, not measured): a thin group with nothing to draw only loads and hands on what is in the buffer,
  and the fixed hardware drops a back-facing or off-target primitive at a rate these passes do not reach. What bound them
  was output memory held while the program ran ([shape-long](findings-shape-long-2026-12-23.md)), and the compute form
  has already taken that away. So this is part of the 1.25 ms, not more on top of it.

## Leaving out what is behind the depth too (word `mcvis`)

58.6 % of all groups (54.2 % of the dear ones) have nothing that passes the depth, far more than the box classes empty, so
the arms above did not time it. With `mcvis` the list, and the cull, also drop what is behind the depth at the start of the
run or covers no sample inside. All four arms below class every primitive with the depth walk and count it, so the
knowledge costs the same in each and the differences are what it would be worth if it were free. One turn of the card:

| arm | 14 programs | all 181 |
|---|---:|---:|
| compute form, nothing classed | 18.88 | 19.12 |
| classed; list of every group | 20.82 | 22.27 |
| + list without the groups of the box classes | 20.83 | 22.12 |
| + without those behind the depth or with no sample | 20.52 | 21.71 |
| + and only the kept primitives | 20.41 | 21.84 |

- The depth skip is worth -0.31 and -0.41 ms more than the box classes, -0.30 and -0.56 against every group (a second
  reading, in a turn where the card slowed: about the same). Under 0.7 ms.
- As this lab does it, the knowledge costs 1.9 and 3.2 ms (second row less first): the arms with it are slower than the
  compute form. A build's classification would be cheaper; it was not written.
- **Textures not proven equal.** The counting arms themselves write some 40 to 50 of the 526 textures as no run of the
  player's form does, even with every group listed (the arms without `mccount` do not; cause not looked for). So each arm
  is compared with its counting control: textures new in all three of its runs and in none of the control's. Groups only:
  16 (14 programs), 0 (181). With the kept primitives only: 77 (14), 65 (181). The box classes against every group: 0.
  The picture's digest was the same in all arms. Read in the code: the classification asks the depth test only, not what
  a primitive writes to stencil when it fails it, and not the depth bias. Which of these, or what else, makes the
  difference was not measured.

## Exactness, if anyone comes back to it

- **Order.** The list is a running sum over the groups in their order and the kept primitives keep their order inside the
  group, so what survives is drawn in the order it was: equal depth and blending give the same pixels, and every pass could
  be compacted. An atomic append (the usual way) would not keep it.
- Left out: index-equal slots; all three corners outside one plane (homogeneous, so any w) or one clip distance negative at
  all three; facing away by more than the slack of snapping to 1/256; a box that holds no pixel centre within 1/128. All
  counted draws have one sample and solid fill; with more samples the box rule is wrong. Under conservative raster nothing
  is left out. A corner with w ≤ 0 or not a number is kept.
- A group the buffer had no place for must stay in the list, whole. The arm would drop it; none occurred.
- Removing a primitive renumbers the ones behind it. No mesh program puts out a per-primitive value (census), so no pixel
  program here receives a primitive's number.
- All ten arms wrote the same 526 textures as five runs of the player's form (73 to 88 of them vary by themselves; those
  by the rule of `scripts/lab/frame.py`: not further off than twice what the player's form is from itself; an arm passed
  when one of its two runs did; single runs differ, and further runs of the unchanged player's form write the same
  differences).

## Run again

`VICTORY_REPLAY_X=meshcs[+mcmerge]+` one of `mccount` (classes; `VICTORY_REPLAY_COUNTS=<file>`, one line a draw), `mcstat`
(pipeline statistics a draw), `mclist` (list of groups; `+mcall` takes every group), `mccull`,
`mcvis` (with `mccount`) (`replay/play/empty.rs`). Shader sets by `VICTORY_LAB_FORM`: `both-atom` or `thin-atom` for `mccount`, `thin-atom-list`,
`thin-atom-cull`, `remap`, each with `cs-atom` and `VICTORY_LAB_TIGHT=1`. **A set must hold the forms of the listed
programs only** (`VICTORY_REPLAY_MESHCS`): a form on a program that is not listed reads a buffer no one bound, and the
card is lost. The scripts of this page's arms are outside Git, `lab\empty-groups` (`arms.py`, `recount.py`;
`sets.py` and `depth.py` for the depth skip).

Not measured: the game, the list threads, a classification inside the compute program.
