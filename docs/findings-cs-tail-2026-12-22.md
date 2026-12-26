# The compute long tail: single dispatches between waits (22 December 2026, claude/cs-tail)

RTX 4070 SUPER, the recorded street frame of 19/12 (`r1219b`, two title frames), the player's programs, `aliascast`.
No game run. Probe: `D:\VIctory-data\tools\cs-tail-probe` (2,000 steps of one dispatch and what follows it, median of 11).
Counts: the replay's stamps zipped one to one with its command listing.

## The tail, taken apart

698 compute passes a title frame, 10.1 ms. 547 of them hold one dispatch: 4.34 ms.

| single-dispatch passes | a frame | ms |
|---|---|---|
| direct dispatch | 485 | 3.88 |
| indirect dispatch that runs | 41 | 0.44 |
| indirect dispatch of zero groups | 23 | 0.02 |

By length: 432 passes of 8 us or less make 1.37 ms; 22 passes of more than 32 us make 1.63 ms and are not tail at all, but
programs with work in them. 99 of the 547 are the layer's own argument clamps (4 us each, 0.40 ms).

## What one step costs (ns; l0 an empty program of 64 threads, l4/l16/l64 that many dependent loads)

| what follows the dispatch | l0 | l4 | l16 | l64 |
|---|---|---|---|---|
| nothing | 44 | 44 | 45 | 188 |
| any unordered-access wait: legacy global, legacy on the written buffer, legacy on another buffer, enhanced global, enhanced buffer, compute scope | 952 | 1516 | 3037 | 9340 |
| two of them in two calls; with a buffer or texture move, in one call or two; our enhanced global beside the title's | 952 | 1516 | 3037 | 9340 |
| enhanced, ALL to ALL, access COMMON | 1032 | 1593 | 3116 | 9418 |
| enhanced, compute scope, access COMMON (execution only) | 1488 | 2040 | 3557 | 9861 |
| enhanced buffer, shading to EXECUTE_INDIRECT (nothing here reads arguments) | 44 | 44 | 46 | 191 |
| a wait, a dispatch of zero groups, a second wait | 1415 | 1978 | 3479 | 9793 |

- A wait after a dispatch is 0.95 us of drain and the program's latency, about 140 ns a dependent load. Sixteen groups
  in place of one add 34 ns to the empty program.
- **The kind does not matter.** Naming the resource, a narrower enhanced scope between compute and compute, a buffer
  barrier: the same number to the nanosecond. So a title that names one resource loses nothing by our global wait.
  Only the stage after matters (a wait for the indirect stage does not stop a dispatch).
- **Barriers with no work between them are one.** Ours next to the title's cost nothing.
- An execution-only barrier is dearer than a UAV wait. `ACCESS_COMMON` is no way to ask for less.
- A wait after a dispatch of zero groups is paid again (+0.3 to 0.46 us). The frame has 23 such passes, 0.02 ms in all.

## The clamp's two moves

Behind a compute dispatch or a draw, the clamp with its wait, without it, and with enhanced buffer barriers in the place
of the legacy moves all take the same time (4,940 ns behind a compute of 3,193; 11,800 behind a small draw of 3,983), and
all of them run after the work before. The move of the scratch buffer alone already serialises the clamp. So the wait in
front of a clamp is free, and there is nothing to take from the barriers around it. Without the clamp the two overlap
(863 ns), which is `VICTORY_CLAMP_GONE` and its kind: the live verdict on those stands (card stall).

The frame agrees. `VICTORY_REPLAY_X=clampwait` (new, a bound: it leaves out every unordered-access wait in front of a
clamp, the title's too) gives 22.02 ms against 22.08 (compute 10.23 against 10.20, graphics 9.75 against 9.90; two runs
each, spread 0.07, picture the same hash): -0.06 ms, nothing.

## What stands between the passes (a title frame)

Between two compute commands: 2,470 times nothing, 459 times a wait, 65 times moves of state alone. Before a single
pass: 184 times one global unordered-access wait and nothing else (1.45 ms of passes), the rest a wait with moves of
textures or of the clamp's scratch buffer. Runs of two to four barrier calls are common (387, 123 and 10 of 1,095 runs in
two frames) and cost what one costs. About 20 times a frame a texture move of ours alone (no wait of the title's) stands
between two dispatches and drains; at most a drain and an overlap each, under 0.1 ms.

## The floor

About 525 of the single passes run something: at 0.95 us that is 0.50 ms of drain. The other 3.8 ms are the latency and
work of the programs, seen one after another because the title declares a wait between them. No barrier of ours adds to
it in a way that can be measured, and no narrower barrier takes from it. It moves only by (a) proving two of the title's
commands independent, settled at 2 % of the waits at a sound reach ("claude/barrier-proof", findings.md), or (b) shorter
programs (the translator). Nothing was built.
