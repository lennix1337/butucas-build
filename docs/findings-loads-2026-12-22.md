# What the translated programs' reads of constants cost (22 December 2026)

The question: the dear mesh and compute programs of the recorded frame (`r1219b`, two title frames) read constants as hundreds of
`rawBufferLoad`s (the dearest mesh program: 652 calls, 580 of one dword, many neighbours in runs of 3 to 16), where the console
did one scalar load of up to 16 dwords. Is there card time in (a) joining them, (b) reading them through a constant buffer view,
(c) removing repeats? RTX 4070 SUPER, no game run. Nothing was built.

## The card, alone (`D:\VIctory-data\tools\uniform-load-probe`)

A compute program of 4096 groups whose every thread reads 64 dwords, the same for all lanes; time per thread and dword at 64
threads with the program that reads nothing taken off. Last column: one wave of 32, 4096 loads each waiting for the one before
(the empty loop is 10.2 ns a turn).

| read | independent, ps a thread and dword | dependent chain of 64, all threads | alone, ns a turn |
|---|---|---|---|
| root SRV (raw), constant or uniform offset | 0.38 | 9.0 us | 22.8 |
| descriptor heap SRV (raw), constant or uniform offset | 0.79 | 17.2 us | 50.4 |
| root or heap CBV, constant offset | 0.08 or less | 19.5 us | 25.0 |
| root CBV, computed offset | 0.16 | | |

At 32 threads the raw reads take half the time or close to it (8.2 to 4.6 us root, 15.1 to 8.2 us heap) but the program that
reads nothing takes longer (1.9 to 3.1 us), so the net prices come out lower: 0.18 root, 0.61 heap.

- (a) **The driver joins neighbours itself.** 64 `Load` and 16 `Load4` of the same bytes take the same time to the tenth of a
  microsecond, root (8.2 us) and heap (15.1 us), 32 and 64 threads. Compute only; no mesh program in the microbench.
- (c) **The driver removes some repeats, not all** (`repeats\` beside the probe, each arm's DXIL holding every load it names):

  | 64 threads, heap SRV | time |
  |---|---|
  | 64 dwords read once | 15.1 us |
  | 16 dwords read 4 times each, one block | 4.7 us, the price of 16 |
  | 16 dwords 4 times, then dwords 0 to 63 in a block the first reads dominate | 15.1 us, the price of 64 |
  | 64 dwords, then the same 64 in a second, separately conditioned block | 29.2 us, the price of 128 |

  A repeat in a block the first read does not dominate is loaded again. The first probe said the opposite for two wrong
  reasons: DXC had removed its same-block repeats before the driver saw them, and its branch arm never ran. A repeat through a
  handle made anew is not measured (DXC removed that arm's repeats too).
- (b) A constant buffer read at a constant offset is close to free (the constant bank); in throughput a raw read through the
  descriptor heap is the dearest form, twice a root SRV's. Where the offset depends on an earlier load it depends on the view:
  a CBV is no better than a root SRV (24.9 against 22.8 ns alone, 19.5 against 9.0 us at 64 threads); against a heap SRV, the
  form heap constants have, the CBV is faster alone (25.0 against 50.4 ns) and at 32 threads (10.9 against 14.5 us), not at 64
  (19.6 against 17.2 us).

## The repeats in the real programs

DXIL of the 17 dear programs as this translator makes them: 6,541 dwords loaded; 70 repeat a read in a dominating block (the
driver removes these), none a read of the same block, and 1,258 a read in a block that does not dominate them (about 210 in each of
four mesh programs, the dearest 211 of 841). The last is a static upper bound: blocks on exclusive paths count too.

## The recorded frame

`lab\pass`, the 17 dear programs, ms a title frame, all sets of a column from one load taking turns, picture the same bytes in
every arm (`eda64058`). Load A: half of the loops within 0.16 ms.

| programs | load A | load B |
|---|---|---|
| this branch's translator, unchanged | 21.84 | 22.03 |
| `sets/now` (translated before the mesh fold: five programs at 128 threads that are at 32 above) | 22.03 | |
| every join the translator has, `VICTORY_SHADER_EXACT=1` with `VICTORY_SHADER_OPT=127` (dearest: 652 load calls to 346) | 22.01 | |
| control: six more instructions a constant dword (compare and select among them), **no** second load | 22.43 | 22.49, 22.40 |
| each constant-offset load issued again where the driver cannot prove it the same (`offset + 4 * group z`), same compare and select | 22.68 | 22.74, 22.75 |

- **The loads are not free.** Issuing the constant-offset loads of the 17 twice (2,566 more load calls, 3,120 dwords; 351 calls
  in the dearest program) costs 0.25 and 0.30 ms over the control, in the graphics passes (load A: graphics +0.22, compute
  +0.01). Read linearly (an inference), the ones there cost about 0.3 ms if each were replaced by nothing; nothing on this card
  replaces them.
- **Joining shows no gain:** +0.17 ms against the unchanged translator, one load. An earlier frame gave +0.02 and +0.39 in two
  orders (docs/tried.md). Left off.
- **The instructions a thread runs count:** the control's 18,754 IR lines over the 17 (2,420 of 14,148 in the dearest) cost 0.59
  and 0.42 ms (load A: graphics +0.65, compute unchanged). That is about 0.02 to 0.03 ms per 1,000 IR lines added across these
  programs. What taking arithmetic out would gain is not measured; the driver folds some of what the DXIL shows.
- Times from separate loads do not resolve 0.1 ms here: the unchanged set read 21.2 to 22.0 ms from one load to another. A
  first reading from one process a set ("the added loads cost nothing", "the control costs 1.2 ms") was wrong on both counts,
  and its join gain compared against `sets/now`.

Kept outside the tree: the sets (`lab\pass\sets\xl-loads-{base,joins,alu,samedup}`, `alu` being the control), load A's table
(`lab\xl-loads\ab-one-load.txt`; loads in `lab\pass\out\rev-xl-loads2` and `rev-xl-loads4`) and the throwaway translator patch
(`lab\xl-loads\perturb-same-and-control.sh`, not rebuilt since).

## The bound by arithmetic

`lab\xl-loads\bound.py`: the constant-offset raw dwords of the 40 busiest compute programs and the 17, times the threads
dispatched, at the throughput prices above and a constant buffer's afterwards.

| a frame | compute | mesh |
|---|---|---|
| each dword once a handle (the script as it is) | 0.38 ms | 0.15 ms |
| every load, since the driver keeps the non-dominating repeats | 0.52 ms | 0.18 ms |

It assumes every thread runs every block, and it is **not a ceiling in the frame**: for the 17 alone it gives 0.21 ms, less than
the 0.25 to 0.30 ms that doubling their loads added. The other compute programs' loads were not tried in the frame at all.

## Why no constant buffer views

- Heap buffers (most of the loads): the program picks them from the view heap by the title's own index, so a constant buffer
  view would have to stand in the same slot as the raw view every other program reads, or in a second run of the heap. The host
  heap has 1,000,000 slots and no room for a second run (`raw_twins=false` in every log of this PC, docs/findings.md 3/12).
- Root constants, and the table constants that `VICTORY_ROOT_CBV=1` promotes: root SRVs. A root CBV needs an address on 256
  bytes and another root signature, and the title places constants on 16. A patch that makes it ask 256 exists
  (`VICTORY_CB_ALIGN256`, off, findings 4/12). Their share of the bound (`bound-root.py`) is 0.17 ms compute and 0.03 ms mesh,
  0.21 and 0.03 counting every load.

## Verdict

Nothing built.

- Joining: the driver's work already, and the switches show no gain.
- Constant buffer views: no slot in the heap on this card. Not tried: root constants as root CBVs with the 256 patch on (about
  0.25 ms by the arithmetic, which is not a ceiling).
- Repeats: **open**. The driver keeps those in blocks the first read does not dominate. By the doubling test's price the 1,258
  in the 17 programs are about 0.1 ms a frame, an extrapolation that is not measured and is under the 0.3 ms or so an in-run A/B
  resolves: no pass on that figure.
