# The light by the frame's time (claude/light-pace, 24 December 2026)

**Corrected the same day** ([probe-life](findings-probe-life-2026-12-24.md)): most of the forced probes counted here came of a fault of ours (constants read a frame early). Without it 288 and 200 are forced, about the title's budget of 256: in the second mended frame (200) old probes are renewed again, in the first (288) they are not.

No game run. The title's code through the decompiler, its programs' listings, the counters and request lists recorded with
the turning frame (rays on, `rec\turn-card3-1120`) and one replay. Addresses and scripts are outside Git.

**The answer is no for a cap on the probes' renewal by time.** The title already caps what it renews, and in the recorded
turning frame the probes it traces past the cap are all at the forced priority. In a view that stands the cap by time would
spare at most some 0.13 ms of card at 38 frames a second and 0.3 at 60, ray traces included (inferred from the counts, not
measured). The 0.48 and 1.15 ms of the probe study were read from the programs that age and schedule the cache alone, and
are wrong. Nothing is built into the layer. **Not closed:** why so many cells have no probe (below).

## What the title already does

- [code, programs] The title has a budget a frame for each of its probe caches: the processor gives the scheduling program
  "trace at most this many": a number of the title's (256 in each) times a scale, or no limit when a flag is off. The jobs
  are sorted by priority and the oldest go first; the rest are copied from the frame before.
- [code, programs] Highest priority (255) is forced: the program read no probe for the cell from the frame before (none
  there, or the cell was not inside the grid it reads), or a flag of the cell changed with a box the title marks. Those are
  all traced, budget or not, and they use the budget up. The boxes are off in the constant blocks found in the recording.
- [data, recorded counters and lists] World cache: 22,654 cells listed; of them 1,841 go to be traced from the first
  class's requests and 20,813 to be copied. 12,892 asked, **1,841 at the forced priority, exactly the number traced**, against a budget of 256. The
  second class: 12,889 asked, 1,841 forced too, 2,325 counted as traced. The 484 more are not the scheduler's: the program
  that verifies the shading adds at that counter's place (read; that it is the same buffer is inferred; when it adds was
  not read). The probe study saw 450 to 480 added
  later in the frame. The second set: 4,008 asked, 2,585 of them new (its traced count was not read).
- So in this turning frame no old probe is renewed, and a cap has nothing to cap. To hold the forced ones back would be to
  light those cells later than the console does.
- The budget binds only when few cells are forced. Scaled by the frame's time it would then take 128 probes fewer of 256
  a budget at 60 frames a second (54 fewer at 38), four budgets. A, C and H of the probe study are some 0.38 microseconds
  of card a world probe: some 0.2 ms at 60 and 0.08 at 38. With every ray trace of the live frame (0.633 ms, not the probes' alone) laid
  on 3,191 probes it is at most some 0.3 ms (0.13 at 38), and only in a view that stands.

A switch that scales the two scales by the frame's time was written, not compiled, and taken out on these numbers (patch
outside Git). It would have needed two new title facts (the instructions that read the scales).

## How long a cell keeps its probe, and what does not fit

- [read, translated programs] Lighting the screen and the hits of the rays set the cell's count to 64. The update that
  runs once a frame takes 1 off it. Only cells with a count above 0 are listed. The probes are packed again every frame by
  place in that list, and the new table of cells is cleared first: a cell off the list keeps no probe. That the programs
  share these buffers is inferred from what they are and do; their bindings were not compared.
- So a cell keeps its probe **64 frames** after it was last asked for: 2.1 s at the console's 30, 1.7 s at 38, 1.1 s at
  60. A cell asked for again between those times is new here and was not on the console. How many are was not measured.
- [data] **The counts do not fit that life in a steady view.** If every forced cell were a first one that then stays 64
  frames, 22,654 listed cells allow some 354 a frame, not 1,841. The second set and the replayed first frame force
  thousands too. The coarse levels' centre, where the program reads no old probe, is not the cause: no cell there is asked
  (seen in the list). What is left, none of it read:
  the grid moved with the camera (a cell that leaves it goes at once, and a level's new slab is all new), the count ends
  sooner than 64 frames, or a cell that is still listed loses its probe. The last could be a fault of ours.
- The number to get first, on the card: dump the cells' counts and the table before and after a recorded frame, and see
  for each forced cell whether it had a probe the frame before. A histogram of the counts also gives how many cells are
  asked again after n frames (the cells at age n-1 less those at age n), which sizes a life held by time. A and B shade
  what is traced (1.7 ms live), so this is where a larger cut of the probes could be, if the forced ones are not real. A longer life also keeps more probes to
  copy and filter each frame.

## The other passes the title renews by frame

Card ms live, camera turning, rays and DLSS (`lab\run-card`, card2-1116, stamps cost 2.3 of 30.0). "Spared" is what holding
the pass to 30 a second by time would take off the average frame: 21 % of it at 38 frames a second, half at 60. These are
ceilings from the whole pass, not measured skips (the probes' row is from the budget, above, and only for a view that
stands). Only the probes have a budget a frame in the title; the others can be thinned only by leaving out a part (a cascade, a face, a table) in turn, and whether the title's jobs allow that was not read.

| pass | now | spared at 38 | at 60 | evenly? |
|---|---:|---:|---:|---|
| indirect light probes | 2.75 | 0.13 | 0.3 | yes, the title's own budget; ceiling with all ray traces, nothing while turning |
| sun shadow cascades 1, 3, 4 (2 had no time in this window) | 1.81 | 0.38 | 0.91 | in turn; shadows of moving things step at 30 under a 60 view, which the console never shows |
| sky dome probe, sky and fog tables | 0.63 | 0.13 | 0.31 | in turn (tables, faces); no camera in them but its height |
| water and weather simulation | 0.59 | 0.13 | 0.30 | a simulation with state: its step would have to be doubled |
| irradiance volume update | 0.17 | 0.04 | 0.09 | not read |
| fog march and froxel light | 1.52 | 0.32 | 0.76 | no: bound to the camera, needs reprojection |
| particles | 0.30 | 0.06 | 0.15 | no: things that move |
| exposure | 0.27 | 0.06 | 0.14 | no: of this frame's picture |
| weathering tiles | 0.23 | 0 | 0 | no: they write this frame's geometry buffer |

Without reprojection and without the cascades there is 0.3 ms at 38 frames a second and 0.7 at 60, and with the probes of
a standing view at most 0.4 and 1.0. The cascades add 0.4 and 0.9.

## The program that integrates the world cache's rays

It is translated "approximately": each half of its 64 lanes takes its own wave results.

- [read, translated program] The only store is made by thread 0. What thread 0 reads is its own half's lane 0, which is
  itself; the sums over the 64 rays go through group memory with a group barrier around every level, so both halves' rays
  are in them; the one wave minimum is of a value that is the same in every lane of the first half. The half whose answers
  are wrong writes nothing. By this reading the light is the console's, and no mend is needed.
- [not measured] No constructed input was run, and the comparison of what the two forms write on the recorded frame did not get
  its turn on the card. The atlas this program writes differs between identical replays (probe study): that is not explained.
