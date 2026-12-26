# From the title's present to the frame's last send, item by item (24 December 2026, claude/last-lists)

**Result: no single exact change found that takes 1 ms off the p95 of this span, so nothing is built.** The span is 5.98 ms
at p50 and 11.75 at p95. Four items would be worth more than 1 ms **if they went away whole** (waits for list
translation 2.0, copy refreshes 1.7, asking the write watch 1.6, the send thread behind the line 1.0); no change at hand
removes more than a part of one. No game run, no build, no replay: flight records and the code.

## What was read

Six openings of 24/12, camera turning, player's settings, both card cuts off, 3,362 frames: 1446, 1450, 1456 (the
executable of the six runs), 1519 (15:19), 1826 and 1833 (17:54; the screen was watched from afar in these two). The
record keeps spans of 5 us and more, so the title's Present is in few frames: the span starts at the end of the title's
last `ExecuteCommandLists` before the line's present (where a Present span is kept it starts there, median 0.00 ms later)
and ends when the send thread is done with the last lists before the host's Present. Scripts outside Git
(`lab\last-lists`; `pdbsym.py` there names a sample's addresses from the executable's symbol file).

| span to | p50 | p90 | p95 | p99 |
|---|---:|---:|---:|---:|
| the line's present job ended | 5.34 | 9.56 | 10.96 | 14.15 |
| the last lists sent | 5.98 | 10.43 | 11.75 | 15.45 |

## Item by item, ms a frame [seen]

"Middle": the fifth of the frames around the median span (5.96 ms). "Longest": the longest tenth (12.58). Last column: what
the span's p95 would lose if the item were gone and nothing took its place: a ceiling.

| item | middle | longest | extra | p95 ceiling |
|---|---:|---:|---:|---:|
| the line waits while list threads translate | 0.62 | 2.81 | 2.20 | -2.02 |
| the line's job: copy refreshes (title memory to the CPU sides) | 1.04 | 2.13 | 1.08 | -1.70 |
| the send thread still at it when the line has done its last job | 0.84 | 1.79 | 0.95 | -1.02 |
| job: asking the write watch | 1.17 | 1.74 | 0.57 | -1.61 |
| job: the lists' steps | 0.61 | 0.81 | 0.20 | -0.70 |
| job: gathering, sends of pieces and mips | 0.18 | 0.58 | 0.39 | -0.41 |
| job: bytes under flights' writes | 0.29 | 0.56 | 0.27 | -0.48 |
| job: waiting for landings (mostly the 256 lists in the air) | 0.14 | 0.49 | 0.35 | -0.16 |
| job: steps given to the card | 0.36 | 0.46 | 0.11 | -0.39 |
| job: no inner span | 0.29 | 0.42 | 0.12 | -0.32 |
| job: copies in the card's memory | 0.18 | 0.40 | 0.22 | -0.28 |
| the line waits, no list thread translating | 0.10 | 0.13 | 0.03 | -0.09 |
| job: other, lock waits, other fork-joins | 0.13 | 0.26 | 0.13 | |

A wake after a list is done is not one of them: 0.14 ms a frame from the end of list work to the job's start.

## The questions

**What could have been done before the present.** Little. Every job after it holds submissions the title made before it,
and a submission is prepared after it is made (rule 1). At the present 0.9 ms of a job begun earlier is left (mean) and 2.1
jobs start after it (3.2 in the longest tenth, 7.3 ms of them). Only translation runs ahead. By the list the line waited
for, in the longest tenth (3.09 ms of the line with no job, taken to the line's present; a list's translation is taken
as its thread's chunks since the Close before [inferred]): ordinary lists begun more than 0.3 ms after the last submission
(behind the title's recording, or taken up late) 1.94, ordinary lists begun within 0.3 ms after one 0.63, lists with our
own work in the stream (run once) 0.13, not for a list 0.40. Taking the waits for once-only streams out moves p95 by 0.04.

**What waits for a thread busy with later work.** A list the line stood for, still in the ready queue: 0.09 ms a frame
(`line.list_in_ready_free_us`, run 1446). The send thread is a queue in order: when the line ends its last job, 2.5 jobs
are unsent (lag 1.00 ms mean; longest tenth 1.79, its p90 4.57). In two log lines of run 1446 it works 6.9 and 8.4 ms a
frame, of it our card copies' lists 4.0 and 5.2 and the recording left to it 1.8 and 1.9.

**What is done twice.** Lists translated anew after the second look: 1.2 to 2.3 thread ms a frame, against 20 to 22 of
translation after the submission because the threads had not got there (counters, runs 1446, 1450, 1833). The write watch
is asked once a job, which rule 1 asks for. A refresh copies a page only if it was written since it was taken [read,
`copy_stale`]; the big copy takes 12.7 to 14.4 MB a frame in some 8 refreshes of 5 us and more.

**What makes 13 of 6.** The column "extra": list translation 2.2, refreshes 1.1, the send thread 1.0, the write watch 0.6,
the rest 1.8 in items under 0.4.

## Candidates

| change | what the records give, p95 of the span | verdict |
|---|---|---|
| send a submission's translated lists while the line stands for the rest | the oldest submission's first list was translated in 31, 27 and 42 % of the line's stands for a translation (`line.stand_lists_ready_prefix_us` over `line.stand_lists_us`, runs 1446, 1450, 1833; the other three 33 to 41 %). That share of the waits: -0.53 to -0.90; less one asking of 0.3 ms where a wait is split: -0.35 to -0.67. Optimistic: time with one list ready counted as time saved | rejected, under 1 ms |
| translate a once-only stream's front before the submission | -0.04 | rejected |
| split the longest copy refresh of each stage by four | -0.91 if the whole job split evenly and for free; its copying is split already (`take_all`) | rejected |
| fewer askings of the write watch | ceiling -1.61 | rejected before: a later submission needs its own walk (rule 1), and one asking for the lists behind was worse (`ASK_LINE`, 3/12) |
| a second thread that prepares the sends | ceiling -1.02 with the whole lag gone; the calls themselves stay | rejected |
| more than 256 lists in the air | ceiling -0.16, a tuned number | rejected |

## What it is worth to the frame

Not nothing: of the order of 1 ms. The card's stamps (every frame stamped in these runs, `VICTORY_FLIGHT_CARD_EVERY=1`),
inside the six windows: the direct queue stands idle between sends 0.5 to 1.7 ms a frame [seen]. By cause, run by run:

| the card's idle booked as | ms a frame |
|---|---:|
| the title had not called yet | 0.12 to 0.41 |
| ours before the hand-over, not taken up, the send thread's work and call (together) | 0.04 to 0.13 |
| sent by another path | 0.34 to 1.13 |

**The last row is ours too** [read, `flight.rs` `idle_why`]: it holds the sends with no hand-over noted (the host copies'
send and the relay's fetch, `K_SENDS`, `K_FETCH`), and what is booked there is the time from the title's call (or from
the card running dry, if the title had called) until we sent them. So the card stands for us **0.4 to 1.25 ms a frame**,
cuts off, anywhere in the frame. How much of it falls between the present and the last send was not taken apart, and the
cuts-on state, where the card waits more, was not either. It is a floor (what the card waits for after a send counts as
work, [feed-card](findings-feed-card-2026-12-24.md)). Shortening our chain can therefore give the frame something of that order
[inferred], not nothing.

## Seen on the way, open

- **The idle host texture sweep and the list threads.** In 27 of 86 sweeps over 3 ms (mean 7.1 ms, once a second) all six
  list threads stand in one long chunk across the sweep; in the same length of time 100 ms earlier never more than one
  [seen]. In those 27 the chunks with a processor record (107 of 162) ran 13 % of their time; the rest they were off the
  processor, nearly all in an address wait (a lock of ours, a park) [seen]. Its effect on this span is nil (0.009 ms a frame
  of the line idle under it); on frame times not measured. What they wait at is not found: the texture registry's lock,
  which the sweep holds, is taken by the title's creations and releases, not by translation [read].
- **List chunks of 8 ms and more** (73 samples of the sampler's in the six runs) stand at our own waits: a settle inside a draw's
  binding 14, the view heaps' locks 18, the submission lock 6, `texture::upload_from` 5, `pieces::gpu_written` 4. Tail
  material: too rare to move this span's p95.
