# The title says which records changed (23 December 2026)

**Figures and the writer list corrected the same day:** [findings-up-records-2026-12-23.md](findings-up-records-2026-12-23.md). Unlike what is told below, the tree keeps the fallback that latches.

**A second reader (23/12):** the conclusion holds (2 thread ms not shown, the switch stays off); three things do not. The list of writers is not
shown complete: the sweep saw only vector copies of 32 bytes. Bytes the card wrote and a landing puts into the heap's memory are not marked. This
branch (`claude/next-said-records`, not merged) dropped the latch that brings back the look at every page after a confirmed miss: the set keeps
`claude/cpu-crowd`'s version, which has it. Its bench measures neither the marking nor the fallback.

The question: heap-sync and the records pool find the records the title copied into its view heap by asking the write watch for
changed pages and comparing every record on them. Renderer port 2 (`VICTORY_PORT_DESCRIPTORS=1`) has the writers say which
slots they wrote. It was left off on 5/12 because no frame gain was seen. Thread ms count now.

No game run. RTX 4070 SUPER, Ryzen 9800X3D.

## Who writes a record into that heap (read in the title's code and ours)

| writer | says it by |
|---|---|
| the title's two table fillers, six 32-byte stores | the patched stores (title facts `descriptors.*`) |
| the title's other copies into a slot (shared tables and one more place) | they look at a byte of the device first; ours is set, so they call `CopyDescriptorsSimple` |
| `Create*View`, `CreateSampler*`, a null view, `CopyDescriptors*`, a mip view of ours | `descriptor::mirror` |
| the title's `memcpy`, `memmove` | the import wrappers |
| the title's `memset` | the import wrapper, added here |

Why the list is taken as complete: all of the title's code was searched for a slot address made with the descriptor size or
with the fillers' offset mask, and every function that holds an address of the heap or takes slots from it (49) was looked at
for a vector copy. **Its limit:** a function handed a heap pointer by one of those, indexing with a plain shift, is not ruled
out by that search. The runtime count is what closes it.

**The one record of 5/12 that no mark had named** is most likely not a writer (inferred; that log holds nothing that settles
it). A store is done before its mark: the fallback reading between the two sees a new record with no mark. `memcpy` marks only
after the whole copy, and our own views write their words before `mirror` takes a lock and marks. The fallback now holds such
a record until the next round's marks are taken, and calls it a miss only if they do not name it.

## A record written after its mark, before the submission

Store, then mark; `take` clears the mark, then the record is read. A record written again after its mark was taken has its
mark set again. All of the title's stores for a list are done before it submits it, so the round of that submission sees
them (x86 keeps one thread's stores in order).

## Cost

Game, 19/12, switch off, a frame: 332 changed pages, 456,000 slots compared, 1,600 mirrored; 1.77 ms asking the watch, 1.17 ms
reading and comparing, 0.52 ms making (wall of the rounds). Threads: heap-sync 2.0 to 2.2 ms, records pool 2.9 to 3.0 ms.
Views and aside (the rest of the 11 ms) are the heap pass, which this does not touch. Switch on (05/12): 96,000 slots told a
frame, **0.8 ms taking them**: that was our side, one locked exchange a slot, not the title's marks. Slots are now taken eight
to an exchange.

Bench `descriptor::sync_bench` (the real `sync_heaps`, the player's switches, other builds running), thread
ms a round, three runs each:

| round | off | on, take as it was | on, take by eights |
|---|---|---|---|
| 20 pages, 320 written, 85 new, 1 Mi slots | 0.20 to 0.21 | 0.16 to 0.17, taking 0.053 | |
| the same, 1,245,184 slots | 0.17 to 0.20 | | 0.12 to 0.13, taking 0.019 |
| 26 pages, 430 written, 107 new, 1,245,184 slots | 0.20 to 0.28 | | 0.14 to 0.19, taking 0.027 to 0.036 |

So 0.05 to 0.09 thread ms a round. A flight record of 20/12 shows 7 to 9 rounds a frame in ordinary play (many more in a slow
scene): **0.4 to 1.3 thread ms a frame in the bench's terms**. The bench asks the watch in 0.07 ms a round, less than the game
(1.77 ms over its rounds), so the game may give more: by the game's own split, 1.5 of the asking and up to 0.8 of the
comparing, less the taking and about 0.2 ms of marks on the title's threads (model: instruction count), **1.2 to 2.0 thread ms**.

## Verdict

**Not shown to reach 2 thread ms. The switch stays off; it is complete to be measured** with `VICTORY_PORT_DESCRIPTORS=1`
(no new title fact). One run with it, against one without, reading the thread ms of `victory-heap-sync` and `victory-records`
and the line `renderer port 2`, settles it; its `view records no store told of` must be 0.

Changed: slots taken eight to a locked exchange; `memset` marked; the fallback confirms a miss a round later and only counts
it; the `heap-sync` line is printed with the switch on when no page was looked at.

Risks: with the fallback only counting, a writer that really is missed leaves a slot with its old view until the fallback's
pages reach it (16 pages every 8 frames: seconds), where before the first miss brought back the look at every page. The
heap's pages are no longer asked about by this thread, so refreshes that read the same blocks ask them first; whether cost
moves to the line is not measured.
