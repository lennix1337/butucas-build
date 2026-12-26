# The title's recorders and render thread (claude/jobs-recorders, 23/12, no game run, no build)

The question: what does a recorder do for each draw besides the list calls, and can one hook higher up take one note a
draw item where the title now makes many calls, or keep a translation from frame to frame?

**Verdict, for the list words only: no hook of that kind is worth 2 thread ms. Nothing is designed or built.** The
device view calls are another item and the verdict does not cover them. Our code on the recorder threads is not all
named (last section but one). Addresses are in the notes on the title's code, outside the tree.

## What a recorder does (code read; samples of the trace of 1/12, 5 recorders, 17,687 samples, 0.95 cores)

| Where the sample was | Share |
|---|---:|
| the title's own code | 61.6 % |
| our executable | 21.2 % |
| ntdll, the C runtime (some of it called by us) | 12.5 % |
| kernel, unknown, driver | 4.7 % |
| any frame of ours in the three the trace keeps | 28 % |

- The title's part is flat: 1,402 functions, the 40 largest hold 29 % of all samples. The largest is 4.5 %.
- That largest one, called the draw walk before, makes no list call on the path read: it picks level of detail, culls
  and appends one 96-byte instance record. Its other callees were not all opened.
- The path of a mesh entry is: bucket loop, material bind (writes the title's own context), one wrapper that flushes the
  dirty groups, one indirect execution. The draw items and buckets are the model's data and stay from frame to frame.
- The wrapper also flushes the pending barrier groups (one list call, when any are pending) and, when some dirty bits are
  set and the context holds a callback, calls it before the flush. Who sets the callback was not looked for. Whatever
  either of them records is inside the calls counted below.
- The two large "makers" are job pool work, not recorders, and make no list call that was seen: the draw item build
  (loops, one copy, then writes its block back from the caches, which this PC does not need; the write-back is 0.27 % of
  title samples, already counted) and a 93 KB SIMD pass that compacts arrays (judged by its calls and a part of it).

## The calls a draw (counted)

The diagnostics logs of 19/12, 294 of them, 2,123 five-second windows of the world (over 2,000 draws, a frame of 20 to
80 ms), each window's list calls translated over its draws:

| median list calls a frame | median draws a frame | calls a draw: p10 | p50 | p90 |
|---:|---:|---:|---:|---:|
| 50,765 | 7,234 | 6.8 | 7.0 | 7.6 |

So a draw costs about 7 **list** calls, not 10 to 30. The title already sends only dirty groups
([next-clean-slots](findings-next-clean-slots-2026-12-23.md)): root constants, a table or two, root views, a pipeline
for 4 draws in 10, index and vertex buffers, barriers, and the draw or indirect execution.

The title also calls the **device** to make views: 11,700 placed and 5,400 constant views a frame
([cpu-title](findings-cpu-title-2026-12-22.md)), about 2.4 a draw (the two counts are of different runs). Those are not
list calls. How many of them the recorder threads make was not counted.

## One note a draw item

| Side | What one note would save | Thread ms a frame |
|---|---|---:|
| recorders | writing the words down, 3.1 ns a call (`list/thin/put_bench.rs`), and the virtual call | 0.15 to 0.3, **a lower bound**: one thread, hot cache, no wake |
| list threads | walking the words, the list's lock and a store, 10 to 30 ns a call (**not measured**) | 0.4 to 1.7 (inferred) |

The recorder figure may be several times low: the trace has a cluster of ours of 1.1 ms there, with copies and thread
wakes, that may be the list front (below; unnamed). With the whole of that cluster and the upper figure of the list
threads the sum is 2.8 ms, and one note removes neither whole (a wake is paid per hand-over, not per call). So the
verdict stands, by less than the bench alone says, and the profile run must split the list front out.

Under 2 ms by the figures of the table even if every call but one went, and a note must still carry what changed: constants and tables are at new
addresses every frame. Exactness would ask for the title's flush written again by us (its dirty masks, both sides
sharing root state), for no more than the figure above. The title's inline packet writers are no way either: they call us
because our list's put pointer and limits are zero, and giving them a buffer saves the same 0.3 ms at most.

## What is kept from frame to frame

The title resets every list and records it anew. It uses no bundle (our list has no method at that slot; inferred that a
call would have shown). It keeps the draw items, bucket lists and pipeline tables; what reaches us is made again each
frame: the instance records, the constants (new addresses in a ring), the tables (new addresses), the indirect
arguments (the card's). So two frames' words differ and there is no translated list to use again.

## The 98 against 137 ms

`VICTORY_NULL_DRAWS` leaves the draws out where the words are translated (`list/thin.rs`, `null_work`), so the title
writes the same words in both runs (read; inferred that the run of 30/11 had this form). Its 39 ms more are not work its
threads do for a draw: the same work runs slower beside our threads ([cpu-hooks](findings-cpu-hooks-2026-12-22.md), the
probe), and recorders also stand ready without a processor (6.4 ms against 3.5 running on the critical path of the trace
of 2/12).

## The render thread

It hands pass jobs to the recorders and joins them; its 6 ms of 19/12 were the fence wait, parked since
(`VICTORY_FENCE_PARK=1`, a player default). Nothing to cut was found.

## Our code on the recorders (measured on the trace of 1/12; no symbols, so by offset)

The trace's frame is 23.6 ms at the median, so the five recorders' 0.95 cores are about 22 thread ms a frame. Some frame
of ours is in 28 % of their samples (6.2 ms). The trace keeps three frames a sample and none under these reaches the
title's code. Grouped by our innermost frame (the groups do not overlap); offsets are in the notes outside the tree:

| Group | Samples of 17,687 | Thread ms a frame | What it is |
|---|---:|---:|---|
| one cluster with its hashing-like leaves, `memcmp` and `memset` under it | 2,540 (14.4 %) | 3.2 | probably view creation and shape hashing (inferred). If so, the cut made since ([cpu-title](findings-cpu-title-2026-12-22.md)) took about 1.3 ms of it, by its bench |
| `NtProtectVirtualMemory` under one chain of ours | 521 (2.9 %) | 0.65 | measured. Probably the guarding of title memory (inferred). Its present value is unknown |
| a second cluster, with copies and most of the thread wakes | 856 (4.8 %) | 1.1 | may be the list front (inferred) |
| the rest of ours | about 1,070 (6 %) | 1.3 | not named |

The wake (`NtAlertThreadByThreadId` and its `Ex` form) is 1.4 % of all recorder samples, most of it inside the second
cluster.

## Left open

- **Our 6.2 ms on the recorders is not named by function.** By the figures above, "nothing above 2 ms" is not shown for
  our code there, only for one note in place of list words.
- **The protection change, 0.65 ms on 1/12**, is a named item for the next processor work (guards and write watch,
  where [cpu-hooks](findings-cpu-hooks-2026-12-22.md) worked; that page did not name it).
- The measurement before any cut: the profile run asked for the job pools (`VICTORY_PROFILE`, diagnostics build of a
  current tree) holds these threads too. Group the `Subrender` threads by our frames. It names the three groups, says
  what is left after the view cut, and counts the view calls the recorders make.

**The bench that would have to show a note's gain first:** the list bench, paired in one process, translating the same
words with the root state words written twice. The difference is what a state word costs a list thread; times 40,000 to
55,000 it is the most one note could give back.
