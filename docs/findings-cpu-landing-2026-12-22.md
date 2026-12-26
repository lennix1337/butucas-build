# Landing and relay: what the thread ms are (22 and 23 December 2026)

No game run. Numbers from records that exist (runs of 19/12, the player's flight records of 20/12), the title's code, and
timing tests on a Ryzen 9800X3D with other builds beside.

## The front, taken apart

Processor cycles of the A/B lines (`control-173149`): relay 9.2 ms a frame, landing pool 13.4. **The sum below does not
close to it**: cycles are of one run, the parts are wall spans and counts of others, and the pool's helpers have no spans.

Relay thread, ms a frame, player's flight records of 20/12 (four windows of gameplay with landings; wall, waits included):

| Part | ms a frame |
|---|---:|
| Merge of fetched pieces (the relay waits for its four threads) | 2.3 to 3.2 (8.0 in a freeze window) |
| Fetch: waiting for the card | 0.87 to 1.9 |
| Which pieces to fetch | 0.40 to 0.60 |
| Releasing the lists' tables | 0.27 to 0.42 |
| Texture read-backs (water maps) | 0.01 to 0.22 |
| Ranges done, told, rest | under 0.2 |

The meter's "read-backs and lists" of the diagnostics runs (2.2 to 3.3 ms) is not the player's cost of those steps.

All landing threads together (meter, `rec-k` / `hairrt-on`): merge 5.8 / 15.8 ms for 371 / 636 pieces, 3,671 / 7,513 pages
looked at (14.7 / 30 MB), 1,936 / 5,457 with a new byte, 2.15 / 10.2 MB stored. That is 1.6 to 2.1 us a page looked at. A
timing test of the same path (private write-watched memory, lines out of the caches, one thread) measures 0.82 us: about
half of the game's figure has no name (preemption and the other thread of a core are inferred, not measured).

Waits put on others (same flight records): `victory-submit` waiting for landings with lists in the air 0.07 to 0.33 ms a
frame; a present or sweep waiting for everything 0.04 to 1.4. The helper's list resets are 0.5 ms a frame in a fast window
and 5 to 20 in the slow ones (p50 10 us, p99 1 to 10 ms): not landing, not looked into here.

The flight record named every pool's batch "landing: spread over threads": the submitting thread's, the heaps' and the
views' were counted as landing by any split by name. Each pool now has its own name.

## What the console did instead

Nothing of this: the card writes into the one memory, so there is no copy back, no compare and no merge. For the water
maps the title knows size and format at creation and reads them by plain pointer.

## Built (on, no switch)

| Change | Before | After | Thread ms a frame |
|---|---:|---:|---:|
| A page that is not there: one access violation, not three | 5.1 us (4.3 to 5.4) | 1.9 us (1.4 to 1.9) | 0.4 (128 pages) to 1.0 (316) |
| Water maps (14 landings): kept buffer, title memory not read where the texels are all of it | 0.16 to 0.21 ms | 0.11 to 0.14 ms | about 0.07 |

- **Water maps are linear.** The title's creator passes tile mode 0. An earlier form of this note claimed 1.6 ms from a
  test that assumed XOR swizzles; the XOR walk built for it had no other user (uploads refuse XOR modes) and is gone.
- **Page test** (`what_a_page_not_there_costs`): memory that is only reserved. The premise, a page not there cannot be
  read, holds for the alias pool (never committed) and for title memory asked with no CPU access (`PAGE_NOACCESS`). A page
  that can be read and not written takes the old path: no gain there, same result.
- **A wrong-bytes fault of the fused newer pass** (`safecopy::merge_newer`, on for the player since `LAND_NEWER_FUSED`):
  where the title held the card's dword already and the CPU side did not, the CPU side stayed behind; the next new dword
  the card wrote there then read as a write of the title's and never landed. Found by reading; how often it happens in a
  run is not measured. Held by `merge_newer_matches_reference_and_recovers_faults`.

## Which bytes the title reads

- Water maps: its CPU reads them (the places are `copyback.*` in the title folder: target create, view setup, query).
- Buffers: no static proof, any code reads by a plain pointer ([findings-said-reads](findings-said-reads-2026-12-22.md)).
  The fault on a piece left on the card is the proof.

What still comes back under the player's switches, from [findings-said-reads](findings-said-reads-2026-12-22.md) (its
figures are already divided by the five the old meter lines were high by): 14 to 16 MB a frame stay on the card, 13.6 to
15 MB (344 to 365 pieces) are fetched. The only census by reason is of 13/12, before the reserved pool was left: of 29 MB,
"read before" 6.4, "unfit" 11.8.

## Priced, not built

| Idea | Arithmetic | Why not |
|---|---|---|
| Leave a touched piece again (the fault stays the proof) | 55 to 81 pieces a frame of 371 to 636 are refused for an old touch on copies left through views (13 to 22 %): 0.8 to 2.0 thread ms of merge at most, plus private copies' marks (not counted) | The gain is that only if the title does not read them each frame, and a marked piece never faults again, so no record says. A new touch lands with every thread held, 1.8 to 2.3 ms, behind the card's queue |
| The fused pass on the title's own address too | 0.82 to 0.76 us a page (player's switches, 4 alternating runs, spread 0.65 to 0.96): 0.2 to 0.4 ms of 3,700 to 7,500 pages | A page not there would fault once more (0.2 to 0.5 ms): nothing left |
| No fault at all for a page that is not there | 128 to 316 pages x 1.9 us = 0.25 to 0.6 ms | Needs the commit state of every section page kept |
| A second view for more pieces (`inplace::beside`) | 299 of 370 pieces go by the title's address | Private memory has no section to view a second time (the heavy copy of the census is private); pool sections are reserved pages |

## Open

One diagnostics run with `VICTORY_LAND_CENSUS=1` names each instruction of the title's and each line of ours that landed a
left piece. A line of ours (a change of mapping, a merge through our view) says nothing about a read, and the mark can then
go at its cause. An instruction of the title's is to be decompiled for how often it runs.
