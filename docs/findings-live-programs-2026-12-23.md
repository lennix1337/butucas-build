# Which forms of the dear programs the live run bound (23 December 2026)

No game run. The question came from [live-set](findings-live-set-2026-12-23.md): the card's gains since 19/12 read in the replay
and seemed not to show in the game. Read from that run's shader cache and log, the recorded street frame (`r1219b`) and two
logs of 19/12.

**No form is lost.** The entries the run's cache has for the frame's programs under the run's settings are the translations
the replay times, byte for byte, and all of them were there before the game started. With them the gain stands **in the
replay**. The gain in the game is not measured.

## The forms (seen)

- **All 1,359 title programs of the frame whose container is in the title's files** have an entry in the run's cache, and every
  one is byte-equal to the retranslation the replay times. So the hair shadow mask has its early exit, the decal
  classification program is in the wide form, and `VICTORY_ROOT_CBV`, series-x, `VICTORY_USER_ZERO` and the rest turn nothing
  off. A pipeline's name in the library holds its code, so a library pipeline cannot be an older form.
  The key was worked out offline, by the cache's own lookup with the run's 425 `VICTORY_*` settings: what the game itself asked
  for each program is in no record.
- **The run translated 2,135 programs anew while loading** (`hits=15387 misses=2135` at 14:15:32, the same to the last line),
  just after a preload that took all of its 25,985 from the cache. None of them is one of the 1,359 under a new set of
  questions: all 1,359 entries were written by 09:18, two hours before the game, and the cache's index (append-only, begun
  that morning) has no frame program among its last 2,135 records. The other way, the same questions with other answers, adds
  no record: 29,405 entries written since the index began, for 29,401 records, leave room for at most 4 such in the whole index. So the 2,135 are programs
  the cache had not met (that the preload does not find their containers is inferred).
- **Replacements:** 65 installed, 18 taken. One is the water program; the recorded frame already holds that replacement, and
  its root signature refuses the plain translation, so earlier replays of "today's translations" timed the live form too. The
  other 17 are walking programs of host ray tracing (13 of them among the frame's programs); a frame recorded with rays off
  cannot time their replacements.
- **Not compared:** 229 of the frame's 1,425 pipelines take no program from that set (containers that are not in the title's
  files, and our own passes). Of the 21 title pipelines the replay lists as dearest, one is among these (0.36 ms).
- No host pipeline was compiled once the world was up (`made=0`, all loaded).

## The replay with the run's own translations

Three processes an arm in one turn of the card, `--loops 5 --timing detailed --awake --buffers vram --only-buffers
name=submission` (the load of the other pages), ms a title frame, on a second build of the same tree.

| arm | ms | runs |
|---|---:|---|
| the recording's own programs, alias copies through a buffer (19/12) | 26.76 | 27.47, 26.47, 26.76 |
| the recording's own programs, alias copies straight | 25.73 | 26.38, 25.69, 25.73 |
| the run's cache entries (the recorded water replacement), alias copies straight | 20.97 | 22.37, 20.97, 20.96 |

**5.8 ms in all: some 1.0 the alias copies, 4.8 the programs**, and 20.97 is inside the 20.8 to 21.3 of other pages. The first
process of an arm can read up to 2 ms high. Without the load option the same ends read 28.13 and 22.59, and 28.26 and 22.68 on
the second build. The picture's digest is the same in every run.

The run's cache entries and today's retranslation are the same bytes, so an arm of one is an arm of the other (22.59 against
22.63 is one input timed twice), and their written textures say nothing of each other beyond what varies between runs.
Against the 19/12 programs, without the load option, 476 textures are under the same names (the straight alias copies change
the others' names), and one differs in two runs that today's arm, with the same programs, does not: taken as variation.

**The replay does not take the run's settings** (`frame.py` drops every `VICTORY_*`; only the word `aliascast` was on). They
reach it through the translations alone; its own passes and barriers are the recording's.

## Alias copies (seen)

Straight live: 72.5 to 72.7 a frame between two textures of one format, 0.0 through a buffer, in the windows with the world up
("twin and alias copies" line). `VICTORY_ALIAS_CAST` reads on.

## The comparison with 19/12

[live-set](findings-live-set-2026-12-23.md) set this run against the run with rays of 19/12 (29.3 by "frame less card idle",
29.1 now), which still had the dear decal program and the alias copies through a buffer. That run's own command stamps show
the decal program at 1.31 ms, and the hair mask already at 0.18 ms (3.58 in the run without rays an hour and a half earlier),
so of the replay's gain only part could differ against it. And the two are not alike: it was a diagnostics build and counted
some 5,400 draws a frame where this run counts some 7,000 (release runs of 19/12: some 6,600); why the kinds of build count
differently is not known. One run each, camera paths not checked. **That pair of numbers cannot say whether the gain is there
in the game.**

## Our own work, standing against turning (seen; 8 and 13 lines of one second, 14:16:24 to 31 and 33 to 46)

| a frame | standing | turning |
|---|---:|---:|
| frame, ms | 29.48 | 30.17 |
| card idle between stamped sends, ms | 3.09 | 1.08 |
| frame less idle, ms | 26.39 | 29.09 |
| draws | 7,145 | 7,015 |
| groups asked by mesh clamps | 32,600 | 18,400 |
| copies the processor wrote, MB | 21.9 | 23.6 |
| our own bytes sent up, MB | 16.7 | 18.0 |
| copy queue, MB | 18.5 | 18.4 |
| texture bytes, MB | 0.20 | 0.28 |
| compare passes / hash passes | 474 / 75 | 467 / 77 |
| sends | 10.9 | 11.3 |
| steps on the submitting thread: fills, copies, refreshes | 146, 2.4, 13,270 | 189, 4.3, 13,550 |

**None of it makes 2.7 ms of card**: 1.7 MB more to copy is some 0.2 ms even at 10 GB/s, the passes and sends are level
(inferred from the counts; these are not card times). Most of the 2.7 is the idle that went (2.0) on a frame 0.7 longer. The
flight line's split by kind (title lists 21.1 to 19.6, title compute 6.4 to 10.4) are spans of sends, not busy time. What the
turning view costs the card by program is not in any record of this run.

## Open, and what settles it

Card time by program in the turning view, and so whether it is the view or something on the card. One game run with command
stamps in the camera window (`VICTORY_GPU_PASS_TRACE=1`, `VICTORY_GPU_PASS_TRACE_START=1`, `VICTORY_FLIGHT_CARD_EVERY=1`, a
flight dump inside it), or a frame recorded there. Not measured either: the driver's code tier of the pipelines the run loaded
([driver tiers](findings-driver-tiers-2026-12-22.md): up to 0.8 ms in the replay with every pipeline new).

## How it was read

The lookup is the cache's own (`find`) made to print the entry instead of translating, in a build without diagnostics (the
translator's identity holds that feature), with the settings the flight recorder's first line lists; nothing was written to
the run's cache. The patch is not in the tree. It changes the cache's format hash, so `victory-gpu`'s `build.rs` has to hash the
unpatched file, or every lookup misses.
