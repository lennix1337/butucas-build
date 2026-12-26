# Who asks for the copies of the turning view, and what an exact rule can take (claude/copies-who, 24 December 2026)

RTX 4070 SUPER. No game run, no replay, no build, nothing built: the records that exist, read again. **The answer is no:**
no exact cut of copies reaches 0.3 ms of card. The largest is 0.06 ms, the exact ones together some 0.2 ms.

Sources. Live: the card stamps of `card2-1116`, the 28 whole frames of its measured window. Recording: `turn-card3-1120`
(turning, rays, two title frames), its commands read from `frame.bin`. Times by class: the replay stamps of 24/12 with the
player's alias cast (`ours-live`, arm `aliascast`, 24 files: three starts, loops 2 to 9). That arm also puts the memory a
submission sends up in the card (`--buffers vram --only-buffers name=submission`). Scripts, outside Git:
`D:\VIctory-data\lab\copies-who` (`rd.py`, `c2.py`, `c3.py`, `c10.py`, `c12.py`; `second.py` for the redundant copies,
the budget, the constants and the uploaded bytes).

## Live (seen)

1,160 copy commands a frame: 1.27 ms in their own stamps and 0.08 ms of barrier stamps in front of them, 1.35 ms in all.
The 1.57 ms and 1,415 commands said before came from the pass reader as it cut frames until the evening of 24/12, by the
title's frame number; it now cuts from one DLSS pass to the next. A live stamp does not name what a copy moves, so the
split below is the replay's. About 155 copies a frame that stand first behind a barrier, in lists with other work, hold
0.63 ms: they carry the wait, not the bytes (inferred).

## By who asks, ms a title frame (recording; the console column is inferred)

| who | ms | commands | MB | on the console |
|---|---:|---:|---:|---|
| alias copies: two views of one memory | 0.326 | 96 | 98.9 | nothing: one memory |
| the title's texture uploads, from PC memory | 0.139 | 89.5 | 0.47 | the title's own copy |
| ours: changed title bytes, card to card (see below) | 0.135 | 523 | 18.5 | nothing: one memory |
| the title's textures read back for its processor | 0.131 | 17 | 4.1 | the processor reads the same memory |
| ours: constants from the card's copy of title memory into the list's scratch | 0.099 | 605 | 1.7 | nothing: read by pointer |
| the title's whole-resource copies | 0.063 | 11 | 16.3 | the title's own copy |
| ours: clamp budget read back | 0.061 | 31.5 | 0 | nothing: the console has no clamp |
| the title's buffer copies on the card | 0.052 | 27 | 0.10 | the title's own copy |
| the depth twin, the title's copy of the depth texture with it | 0.051 | 3 | 16.6 | one memory |
| ours: zeroing the clamp budget | 0.041 | 34.5 | 0 | nothing: the console has no clamp |
| the rest (texture to texture, queries, ray tracing) | 0.050 | 20.5 | 1.9 | |
| sum | 1.148 | 1,455 | | |

No resolve is in this frame. The structure copies are not among the copies (0.02 ms live). The stamps of a copy hold the
wait of the barrier before it, so a class is worth no more than its figure and often less.

**Where the changed bytes lie.** In the game the up queue (`VICTORY_UP_QUEUE`, on) brings them over the bus, outside the
drawing queue, into a buffer on the card (`set1224-1224-1110`: median 13 MB a frame, at most 17.7); the drawing queue copies
them from there, card to card. In a recording the up queue is off and they are copies from the upload heap; the arm above
keeps that heap in the card, so its 0.135 ms is the game's path. No bus cost of these is left on the drawing queue.

## Copies nobody needs

| kind | number (recording) | ms | exact rule |
|---|---|---:|---|
| alias copy whose source nothing could write since the last copy into the view: no draw or dispatch ran while it stood in a write state | 16 of 96 (18 in the second recorded frame) | 0.057 | yes, see below |
| alias copy whose source was written | the other 80 | 0.27 | no: needs a view of the source itself, and proof that no draw writes it while reading it |
| alias copy with no read through a table before the next write ([ours-live](findings-ours-live-2026-12-24.md)) | 44 of 96 | not measured | no: a read by a number from memory is not seen |
| constants copied again from a source range already copied in the same list, no state change of the source between | 498 of 605 | 0.058 | not proven: a shader write with no state change is not seen |
| clamp budget read back: its words go to the statistics only | 31.5 | 0.061 | yes, but it takes away the counts of refused work. The zeros must stay |
| upload into a buffer of the same range with the bytes the last upload there held | 23.5 of 526 (497 have no earlier upload of the same range) | 0.022 | whether the card wrote there between is not checked |
| uploaded bytes equal to what the destination held (recorded contents, then earlier uploads), by byte | 13.4 of 17.8 MB in the second frame (11.5 MB of the upload are zeros) | under 0.10 | no: the processor does not know what the card wrote, and the commands stay |
| upload into a texture of the same bytes | 1.5 of 89.5 | 0.005 | under the noise |
| the copy of the depth texture at 1440p that no pass reads | 1 | under 0.032 ([pc-table](findings-pc-table-2026-12-23.md)) | no: the layer does not know the readers |

The exact and the nearly exact ones (alias at rest, repeated constants, repeated uploads, the read back) are some 0.2 ms
together. With the unchanged bytes and the depth copy, which have no rule, some 0.3, in pieces of 0.10 and less. The budget's
zeros are not a diagnostic: word 0 is what the list's clamps have charged, and past 2^27 records run empty
(`indirect.rs`, `HostList::budget`). All alias copies left out, which is not exact, measured -0.25 ms in the street frame
([pc-table](findings-pc-table-2026-12-23.md)).

## One wasted copy with a known cause, not written

In game, 72.5 alias copies a frame are recorded, 9 left out, 44 recorded at submission (`card2-1116`, the line "twin and
alias copies"). In `host/lists.rs` the prelude asks `alias.due()` first and only after it marks as written every texture of
the list that rests in a write state (read in the code). That mark is newer than the copy the same prelude records, so the
next list that reads the view copies again. Seen in the recording: all 24 of the redundant copies that have an earlier copy
in the capture follow one made where the source rested in unordered access. The narrow change: mark the sources of the due
aliases that rest in a write state before `due()`, not after. It keeps the rule (argued, not proven: such a source is due
either way, the copy is behind every earlier list, and a write by the list's own commands is noted in `wrote`). Not the
whole loop over the states: that would also change when a view resting in a write state is copied. At most 0.06 ms in the
recording, under the noise of a live A/B; not written.

## Not measured

Why the live copies take 1.35 ms and the replay's 1.15. Whether the title's read-backs hold the same bytes as the frame
before (the processor cannot know it when it records, so it gives no exact rule). What the card wrote into the destinations
of the uploads inside the frame.
