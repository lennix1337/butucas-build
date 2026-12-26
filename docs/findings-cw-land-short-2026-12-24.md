# The end of a landing, shortened (24/12, claude/cw-land-short)

Built, on by default, `VICTORY_LAND_SHORT=0` is the path as it was. All of it is
`host/relay.rs`. **No game run and no replay: the gain is read from records and
inferred.** It is below what one run can see.

## Why

In the six runs of [findings-live-cuts-2026-12-24.md](findings-live-cuts-2026-12-24.md)
a faster card left the processor side setting the pace. One link of that chain is
ours alone: the relay's landing before the title's end fence.

## What changes

**Told before our own objects are put away.** After a flight's read-backs the
landing gave the card plan's lists back (`card_done`), returned the lists of
ours to their pool (`Taken::landed`) and freed the descriptor slots of the
title's lists (`release_tables`), and only then went on to the next write or
fence signal. These now wait until every write and signal of the batch has
been told, still before `FINISHED` and `bury` (`Host::put_away`). Read in the
code: none of the three writes title memory, and nothing the title is told
hangs on them. Read-backs and `fresh::own` stay where they were.

## What the records say

Records of 24/12, the landing before the end fence whose telling comes last
before the title's frame start, mean of 537 to 562 frames, ms. Off and on are the
two card cuts of those runs, not this switch.

| | off (1446) | off (1456) | on (1452) | on (1454) |
|---|---|---|---|---|
| landing begins to fence told | 0.68 | 0.68 | 1.29 | 0.99 |
| our own objects before the fence | 0.07 | 0.10 | 0.10 | 0.13 |

So the end fence should come 0.07 to 0.13 ms sooner (inferred). That is below the
0.3 ms a change has to predict to be built for its own sake, and below what one
run can see. It is in because it adds no work and leaves the picture as it was:
the same calls, in another order.

Releasing the tables is 1.6 to 1.9 ms a frame of the relay's time over all
landings (recorder on), and each signal of a batch now comes before that of its
batch.

## Rejected: the fetch in two halves

Built first (commit b98de6839), then taken out. A fetch on the copy queue went
as two lists with a fence value each, and the first half was merged while the
second copied. The gain was modelled as `min(fetch - floor, merge) / 2`, 0.03 to
0.06 ms (the floor, 77 to 86 us, is the 10th percentile of all fetches). The model
takes two half merges to cost the wall time of one. They do not (read in
`land.rs`, the effect on the frame not measured):

- each merge is a fork and join of its own on the landing pool, 4 threads, and a
  job is about 256 KiB; about 70 % of the merges of these records fork
  (`landing: spread over threads`, 68 to 73 %);
- 2 to 4 jobs are one round as one merge and two rounds as two halves; with 2 jobs
  each half is one job, which the relay's thread does alone, one after the other;
- a job is 0.13 to 0.15 ms (5.9 to 7.0 thread ms over 47 to 49 jobs a frame in the
  log of 1454), more than the whole modelled gain.

The sign of the gain is unknown, and every fetch of two pieces or more, the tiny
ones too, would cost one more list, submission and signal.

## Checked

The crate's own tests that land card bytes through the relay, on the card of this
PC, each in a process of its own, with the switch on and off. Card settings as
the player's (`CARD_BUFFERS_MIN_KB=64`, relay 2 with the copy queue):

| test | switch on | switch off |
|---|---|---|
| `declared_writes_beside_the_titles_own_stay` (800 submissions; title memory and the card against a model) | passed | passed |
| `copies_stand_where_the_list_has_them_on_the_card`, `.._mixed` | passed | passed |
| `copy_draw_copy_draw` | passed | passed |
| `each_submission_reads_its_own_copy_on_the_card`, `a_list_sent_behind_an_unwaited_upload_reads_its_bytes` | passed | passed |
| `a_result_caught_in_between_is_put_right` (with `FETCH_CHECK=1`; it fails without it, as it asks for it) | passed | passed |
| `a_slot_written_behind_the_lists_in_the_air` (failed on its timing condition in 2 of 3 earlier runs with the switch off) | passed | passed |
| `writes_through_picked_views_come_back` | failed | failed |

The last one fails at "it is found" on the base code too (86c9d2054's
`relay.rs`): not this change's.

With the D3D12 debug layer (diagnostics build, the messages printed for the length
of the check) both tests tried pass and **the layer is not silent**, the same with
the switch on, off and on the base code: `declared_writes_..` gets one warning (a
wait for fence value 0), `copies_stand_.._on_the_card` about 188 errors of
resource state (a title buffer's card copy, promoted to copy source, written
without a barrier). Not this change's, and not looked into here: whether the game
takes that path is not known.

## The confirmation run

A record with `VICTORY_LAND_SHORT=0` and one without, same executable. In the
record, "landing begins to fence told" (the table above) should fall by about
0.1 ms. The frame's own change is below the noise of a run.
