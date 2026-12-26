# What a statement of the title would take off list translation (22 December 2026)

No game run, no card run; the layer is not changed, only its table bench. The question: which per-draw work of the list
threads is found by asking or looking again, and could be said by the title instead.

**Verdict.** Nothing built. No statement of the title found removes the bulk: views written into slots the table was not
in before, and the readiness of what they show. Two smaller items are open, at the edge of 0.3 ms of p95.

## The bench was not the player's, and is now

The player runs `VICTORY_ROOT_CBV=1`: constants within the root budget are root views, not table slots. The bench had
promoted none. It now does, and places `LISTBENCH_PAST` of a hundred tables past the host heap's 500,000 slots, where a
table is still made afresh. Default 73: the part of the 16 MiB ring of tables (Series X; 8 MiB on Series S, 47) past
that slot when the ring begins at the start of R2, slot 360,448. That is arithmetic from the heap's sizes, not a count.

In the game tables are still made afresh with `ROOT_CBV=1`: the diagnostics logs of 19/12 (`data-run-rec-*`, world
frames) ask for 10,000 to 13,000 runs of dynamic slots a frame, which is a table made afresh (and, a few, a root buffer
bound through a table). How they split between "past the host's slots" and "a constant not promoted" is not counted,
nor how many tables a frame come from the persistent heaps. Card fills there are about 800 a frame, in the bind.

## Times [bench]

8,208 tables a frame, six threads, median thread ms a frame, four alternated runs each, other builds running on the
machine (`python scripts/lab/listbench.py <test exe> KEY=VALUE`; the exe of `cargo test --locked --profile quick -p
victory-gpu --lib --no-run`):

| | thread ms |
|---|---|
| player's (73 past) | 31.6 to 32.4 |
| all direct (`LISTBENCH_PAST=0`) | 29.6 to 30.2 |
| all made afresh (`LISTBENCH_PAST=100`) | 29.6 to 30.4 |
| half and half (`LISTBENCH_PAST=50`) | 32.8 to 33.5 |
| as before this change (`VICTORY_ROOT_CBV=0 LISTBENCH_PAST=0`, three runs) | 42.6 to 44.4 |

A direct table is not cheaper than one made afresh here. Stacks of the six list threads (share of their running
samples), player's mix: `State::tables` 88 %, of it the tables made afresh 60 and the direct ones 27; view creation 26,
`readable` 21, `mirror_draw_batch` 14. All direct: `mirror_draw_batch` 45, `readable` 24, `keep_swap` 17, and 17 % of the
samples in the lock itself. The second look at the records does not stand out (`Looked::look`, 1 %).

## What a thread-ms is worth

From [findings-list-next](findings-list-next-2026-12-22.md), 25 % less list work (about 20 thread-ms): all frames, 1.0 to
1.9 ms of interval p95, so **0.05 to 0.095 ms a thread-ms**; frames the present does not hold (where card cuts lead),
2.7 to 4.1, so **0.13 to 0.2**. Both are upper bounds of a model. 0.3 ms takes 3 to 6 thread-ms, or 1.5 to 2.3.

## The candidates

| what | size | verdict |
|---|---|---|
| records read again at the submission (`THIN_VERIFY`); for tables of the ring the title's slab lap says it (`VICTORY_THIN_RING_LOOKS`, off) | `THIN_VERIFY=0` against 1: median 0.9 thread-ms of seven pairs (0 to 1.35), the whole of keeping and looking, so more than the cut; the game has more tables than the bench, say 1.5 [model] | **open**: 0.05 to 0.14 ms over all frames, 0.12 to 0.3 without the present holding. Its price: `FRESH_RING_KEYS` and `DIRECT_RING_READY` (player defaults) must take the slab's lap as their proof, or they stop hitting. Measure first: records looked at again in a game frame |
| one kind of table (the ring's slots within the host's, or all of it made afresh); ours, not a title statement | bench: 73 past against 0 or 100, 1.5 to 2.5 thread-ms; why a mix costs more than either is not traced | **open**, same range or above. Measure first: trace the mix's cost on the bench, count the game's tables past the host's slots |
| the filler says a new table's layout | the key's record reads, part of the 6 % of the tables made afresh's own code | rejected: it does not say the contents repeat, which is what the key is for |
| a table the title did not dirty | 0 | already said: same address, or no word |
| constant windows | the card fills, about 800 a frame, in the bind | rejected: a new address each time, the fill stays |
| persistent tables' writes | they are device calls, ours already | already said |
| lists translated anew (0.35 a frame) | part of 0.19 to 0.40 ms of mean wait at most | rejected: the records really changed |
