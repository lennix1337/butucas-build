# What a stall was: the recorder says why a long span took its time (22 December 2026, claude/stall-names)

No game run. A probe outside the tree (`<data dir>\tools\dispatch-probe`), a throwaway test in the crate, and
the existing bench. It is for the question of [findings-late-session](findings-late-session-2026-12-22.md): at
the end of a long session one list chunk takes 15 to 20 ms and one list reset 10 ms with nothing named
inside, and the candidates are memory made again, driver calls on a full card, page faults, a lock or no
processor.

## The probe: thread profiling's dispatch data

`EnableThreadProfiling(THREAD_PROFILING_FLAG_DISPATCH)`, on the thread itself, no administrator rights.
`ReadThreadProfilingData` gives the context switches and cycles since it was enabled and a bit for each
`KWAIT_REASON` of the switches since the last read. RTX 4070 SUPER PC, Windows 11 26200, other work running.

| what the thread did | wall ms | on a processor ms | switches | wait bits |
|---|---:|---:|---:|---|
| nothing | 0.00 | 0.00 | 0 | none |
| work, 20 ms, alone | 20.0 | 20.0 | 0 to 3 | none, or 30 `WrQuantumEnd`, 31 `WrDispatchInt` |
| `Sleep(20)` | 20 to 40 | 0.04 | 1 | 6 `UserRequest` |
| event wait | 18 to 37 | 0.01 | 1 | 6 `UserRequest` |
| contended SRW lock | 16 to 18 | 0.01 | 1 | 37 `WrAlertByThreadId` |
| contended `std` mutex | 16 to 18 | 0.02 | 1 | 37 `WrAlertByThreadId` |
| 256 MiB made, touched, freed (66,000 soft faults) | 26 to 30 | 26 to 28 | 2 to 43 | 30, 31 |
| 200 pages read from the disk by faults | 40 to 48 | 4 to 6 | 200 | 0 `Executive` |
| 200 `ReadFile`s past the cache | 17 to 23 | 2 to 4 | 200 | 0 `Executive` |
| small allocations beside 8 threads making and freeing memory | 5 | 5 | 2 to 6 | 28 `WrPushLock` |
| 1 s of work beside 32 busy threads | 1,000 | 340 to 610 | 81 to 198 | 30, 31 only |

Cost: a read **8 to 11 ns** (a user-mode copy; `QueryThreadCycleTime`, which the three spans with processor
time used, is 230 to 450 ns and gives the same count), enabling 1 us once a thread.

**What it does not tell apart:** a page read from disk and a system call that waits are both `Executive`.
Bit 37 is every wait for another thread: locks, and also `park_timeout`, `Condvar::wait_timeout` and a
channel's `recv_timeout`. The bits say that a reason happened inside the span, not for how long.

**The next best thing that does, without administrator rights: where the thread stands.** With 1,000 page
reads by faults, 166 of the looks that found the thread waiting had its instruction pointer in the faulting
code; with 1,000 `ReadFile`s, 27 of 27 had it just past a `syscall` instruction (`0F 05`) in ntdll, and so had
a sleeping thread (18 of 18). A look (suspend, context, resume) holds the thread 20 us in the median; one of
a thread inside a page fault returns once the page is there. (The system's thread list says `Executive` for
both too, and costs 1.2 ms a query.)

## Built (on with the recorder, no switch of its own)

`docs/render/10-tools-and-debugging.md` says what the dump holds and how to read it. In short: every span and
timed driver call reads the counters at its beginning; one of 5 ms or more reads them again and writes its
processor time, wait bits and large allocations. `victory-flight-sampler` wakes every 4 ms, looks at a list
chunk or reset that has stood 8 ms (thread state and wait reason just before, instruction pointer, in a
system call or not, the stack unwound over a copy of it), and notes the process's faults and commit. Frames
far over the median are marked. `scripts/flight/summary.py` says all of it in words: off the processor, the
looks' states name the cause; without a look, the bits do only when they are of one kind, else the span is
counted as more than one reason. Waits and loading by design (the title's frame wait, its present, the
storage requests) are said apart.

The sampler and a landing that holds every other thread (`lazy::others_held`) suspend under one lock
(`freeze::SUSPENDING`): without it each can suspend the other and nothing runs again. A thrown-away test of
600 watched spans with landings in them stopped for good 3 of 3 times without the lock, and ended in 9 s
with it.

The stack is unwound with the images' own tables (`RtlVirtualUnwind` over the copy), not scanned for values
that look like code: the scan of the freeze line, tried first, named functions whose calls had already
returned.

Rings: 32 of 1 MiB were all taken in the records of 20/12 (the pools' helpers had none). 64 more of 256 KiB:
at most 16 MiB more, made as threads record.

## Cost, measured by the bench (`the_record_path_costs_little`, `quick` profile)

| | ns |
|---|---:|
| a read of the thread's counters | 9 |
| a span too short to keep, open and close (was 14 with the clock alone) | 23 |
| a watched span's two marks | 8 |
| a large allocation or free counted | 2 |
| a long span with its details | 54 |
| a frame judged against the median, once a present | 170 |

A normal frame pays 9 ns a span more. The logs of 19/12 have 5,400 to 6,200 spans a frame over all threads:
**0.05 to 0.06 ms a frame summed over every thread**, so under 0.05 ms for any one thread as long as no
thread opens 5,500 of them. The spans a thread opens are not counted apart for those too short to keep;
the kept ones are at most 25 a frame a thread. The sampler's own thread: 250 wakes a second of about 1 us,
and 1.2 ms once a second for the hard faults, at normal priority (above it only to look).

## Checked, and not

- A thrown-away test forced, on a watched thread: work, sleep, a contended mutex, large allocations, 300 page
  reads from disk and a timed call. The dump and `summary.py` named each by its cause, with the right function
  of ours in each stack, and the disk reads as "memory from the disk". Again with 250 page reads and the looks'
  states: state 5, reason 0, outside a system call, hard faults up, "memory from the disk".
- The same with 300 stalls of 14 ms each allocating from the process heap and asking for modules (the heap's
  and the loader's locks held while looked at): 401 looks, no hang.
- **Not in the game.** What the title's threads that reset lists answer to a look, and the driver's frames
  in a real stall, are first seen in the next long session's dump.
- Not seen by it: a stall under 8 ms or on another thread than a chunk's or reset's has no stack; memory made
  through `VirtualAlloc` or on the card is not in `made`; a wait inside a system call does not say on what.
