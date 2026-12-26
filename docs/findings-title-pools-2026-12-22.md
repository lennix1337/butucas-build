# The title's fixed pools in long sessions (22/12, read in the code; nothing seen full in a run)

Review items C5 and C6. `victory_loader::title_pools` now says each pool's high-water mark in the log ("title
pools, ..." lines); no pool was made larger, because no load that fills one is known. In the owner's 36-minute
session of 20/12 and in the crash logs kept, no crash lies in the code of any of them.

| Pool | When it has no room (code) | What is not known |
|---|---|---|
| Job contexts (38,496 B each) | the take traps | its size (a config lookup at boot, default 1) and the most batches that run at once |
| Objects of 304 B (one global pool) | the take traps; its other way out returns null | size (same lookup) and demand |
| 48-byte draw records | grown to 40,000 with a safe end by `record_room` (40,000 of the title's 20,000 in the log) | nothing |
| 24 record pools shaders read (8 to 1,580 B; #9 is the 32-byte one) | the record gets no slot and is tried at its next rebuild, no crash there; on the path that looks again under the lock the slot number stored is meaningless and is freed at the next rebuild | sizes and demand; which records take the locked path |
| Record sets (typed parameter lists) | the capacity is 16 bits and the growth does not look: past 65,535 bytes the set writes outside its memory; one record type is never merged by the title's compaction | whether any set ever gets near: the mark is the largest capacity given |

What would justify a change: a mark at or near a size. Then more room is the fix for the pools (the count asked of
the config lookup for the two pools of objects and contexts, the lookup's answer and the slab for a record pool),
and the slot number on the locked path is to be made the empty mark. A record set cannot hold more than its field
says: there the producer of the records is to be found.
