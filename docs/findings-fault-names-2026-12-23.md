# Names for what stands at a guarded page, and the flight record written whole (claude/fault-names, 23/12, no game run)

## What was missing

In the street of 23/12, from second 65 to 71 of the recorder, the five recorder threads lost some 22 thread ms a frame in
write faults on guarded pages, some 15 of them in faults of 2 ms or more. The faults of 5 ms or more, the ones whose
processor time the record holds (131 of the 587 of 2 ms or more), were on a processor 0.2 % of their time: they waited.
At what, the record does not say: not which page, which writer, which lock nor who held it. That it was mostly a lock of
ours is inferred. Under 5 % of the time in faults of 2 ms or more was landing card bytes. 41 of the
66 long frames of the street came after the record ended. 36 thread ms of slices of the title's parallel tasks had no
function name.

## What is there now (`VICTORY_FLIGHT_NAMES=1`, off by default)

| In the record | What it says |
|---|---|
| `fault` (one a write fault of 5 us or more) | how it came out; the writing instruction; what of the title lies at the page (by the layer's own registries: buffer, window, descriptor heap, command chunks); which line of ours had guarded the block and over how long a range; time changing protections and time landing card bytes, each without the other and without the waits for our locks |
| its waits | for each lock it found taken (guards, block claim, view table, mapping): how long, the holder's thread and source line, how long it had held it when the wait began, and a thread that waited to have it alone ahead |
| `held: <lock>` | every hold of those locks of 5 us or more, on its holder's thread |
| `flight-<run>-whole-0.bin` | every ring's events appended ten times a second from the first present on: no long frame is without a record, also when the run is ended from outside. The capture's flight copy takes it along |
| `title job`, `title task` (with `VICTORY_JOB_TIMES=1`) | each job and task body of 5 us or more with the function it runs, the slices of parallel tasks among them |

One fault was found on the way: the job namer left out, without a word, a facts line it could not read (the reason the
slices of 23/12 came out as one nameless row). Every line must read now, or the hook says which fact is wrong.

## The reading script (outside Git)

It takes the measured window from the capture folder. "What stood" holds waits alone: a fault's waits and the rest of its
time, spans named as waits, and the time a span of 5 ms or more was off a processor. Spans and jobs not known to wait are
listed apart. Where the holder of a lock was itself in a fault and waiting, that lock and its holder follow: the guards
held at `watch/ring_soft.rs` are a fault waiting for block claims, not the cause.

## Shown without the game

- A constructed fault through the layer's own handler (two views of a section, guarded by an asking; `quick` profile):
  with the guards held alone by another thread for 45 ms, a block's claim held for 50 ms, and a reader of the guards with a
  second thread waiting behind it to have them alone, the record named in each case the right holder thread, the source
  line that took the lock, the waiting thread and its line, the line of the asking that had guarded the block and its
  range. Wait times read 45.4, 48.1 and 50.1 ms. The test was not kept.
- The same way, with a fault waiting for a block claim under the shared guards, a thread waiting to have the guards alone
  and a second fault behind it: the reading script named the first fault's lock and holder behind the second's wait.
- A block opened with 64 pieces left on the card read 2,599 us landing and 142 us changing protections.
- Job and task spans came out with their functions' offsets, and the notes' facts folder reads with the stricter parser.
- The reading script (outside Git) on the three dumps of the run of 23/12, which have no names: from second 65 to 71 the
  five recorder threads stand 4.2 to 4.75 ms a frame each in faults, 2.8 to 3.2 of it in faults of 2 ms or more.
- A made record of 60 s at 250,000 events a second (14.6 million, 447 MiB): the script read it in 6.2 s at 619 MiB.

## Cost

This PC, `quick` profile, other builds beside; microbenches not kept but for `write_fault_cost`.

| | switch off | switch on |
|---|---:|---:|
| guards' lock taken and let go, shared or alone, no one else | 10.0 ns | 14.2 to 14.7 ns |
| one block's claim | 27.7 to 28.4 ns | 28.5 to 29.3 ns |
| a fault's notes, too short to write | 1.1 ns | 23 to 25 ns |
| 64 blocks noted as guarded | 0.3 ns | 25 ns |
| a whole fault through the handler: stored beside / left out / opened (2 runs) | 2.18-2.19 / 1.98-1.99 / 4.70-4.74 us | 2.20-2.21 / 1.99-2.00 / 4.74-4.84 us |
| the writer's thread, an event | | 16 ns |

At some 200 faults and some hundreds of lock holds a frame that is under 0.05 thread ms (computed from the table, not
measured in the game). The file: the record of 23/12 had 52,000 events a second; with the faults' details, the holds and the
jobs it may come to some 250,000, 8 MB a second (an estimate, not measured), 32 bytes an event.

The costs above were measured before the landing's time moved from the handler to where bytes land: that takes two clock
reads out of every fault and puts two into one that lands.

## What it does not say

- Faults, holds and jobs under 5 us are not written, as no span is.
- Only the four locks above are named. A wait inside the kernel's change of a protection shows as protection time; who
  else was changing protections then is read from the holds that overlap. Any other wait is left as "no lock of ours".
- The holder is the one seen when the wait began; a lock passed on several times within one wait shows in the holds.
- What lies at a page is asked up to 100 ms after the fault: a buffer let go in between shows as "no copy of ours", as
  does memory none of those registries hold.
- A thread that ends within the last tenth of a second may take its last events with it.

## Read in the code, to be decided by the run (inferred, not shown)

- A refresh's guarding holds the guards' lock shared over all its protection changes. A thread that then wants it alone
  waits for that, and every reader that comes after it, faults among them, waits behind.
- A block's claim is held over a protection change too, and the street's log counts some 170 parks of claims a frame.
