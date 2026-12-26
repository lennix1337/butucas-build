# The title's processor work, asked as of a PC game (23 December 2026)

**Corrected by the second reader (23/12); where the text below says more, this holds.** The shadow patch has no site: the job named is the cascades' compute resolve, not their drawing, and one clear
covers the whole atlas. The 5 to 8 thread ms are a share by command count, an upper bound. The 22.6 ms of faults on the recorders are from the seconds of world entry and were still falling (some 17
at the record's end, 12 of them waits). Four loop slices for eight has no support and may lengthen the chain.

No game run, no build. The title's code through the decompiler, the job times of the live run of 23/12 (22 windows of the street,
28.8 to 36.1 fps) and the recorded frame. Addresses are in the notes on the title's code, outside the tree.

**Verdict: no patch found that takes a large part of the title's processor work and leaves all of the picture renewed 60 times a
second.** The title has no 60 a second mode to switch on. The one large lever seen is per view: renewing the far slices of the
shadow atlas every other frame (5 to 8 thread ms inferred, not measured).

## The rate the title believes it runs at

It is told 60: its frame time is 16,666 us, the shortest step of its timers 1/60 s, and its frame rate getter answers 60. The
step itself is the real time of the frame.

| What could be a "60 mode" | Read |
|---|---|
| readers of the frame rate | two: a script function and one deferred queue, which takes half as many items a frame from 60 up. It is on now |
| readers of the timer's fps field | five, all a velocity (distance by 1 / step) |
| readers of the timer's step | 100 functions; none holds a constant for 1/60, 1/30, 16.66, 33.33, 60 or 30 |
| staggers by the frame counter | small ones only (a light attribute one frame in four); searched by text, not proved complete |

A correction to an older note: two animation functions thought to scale by the frame rate do not; they share a constant table.

## Audio is paced by time already

The three audio jobs run 188, 400 and 400 times a second whatever the frame rate (1 % spread; per frame 5 %). They are 375 thread
ms a second: 11.3 ms a frame at 33 fps, 6.25 at 60. A budget that takes all title work as once a frame counts some 5 ms too many
for these jobs (more with our own audio threads, not measured by the second). Nothing to patch.

## The job pools by kind (125 ms a frame)

| Kind | ms a frame | Could be renewed 30 times a second |
|---|---:|---|
| preparing what is drawn: pass recording, culling, a model's matrices, ranges of draw items | ~36 | only as part of a whole view that is renewed less often |
| slices of parallel loops, 2,750 jobs a frame | 36 | not known: the run did not name their bodies (the facts are mended since) |
| audio | 12 | already paced by time |
| update of entities in dependency order | 2.5 | no: moving things would move at 30 |
| named tasks (executor and bodies) | 5 | no: small, and simulation among them |
| the rest, partly not identified | ~33 | not known |

Waiting and spinning: no job was put back to the queue in any window, workers sleep without spinning. Off-processor time inside
jobs matches the waits in our fault handler on pool threads (9.2 ms a frame of the flight record).

## Shadow views

Of 5,078 graphics executions of a title frame, 1,201 draw the 1024x4096 depth target, one list a 1024 slice: 221, 191, 716, 73.
The last three every other frame would leave out 490 executions a frame in the mean, about 6 % of all work commands. By share of
the list and recorder threads' time that is 5 to 8 thread ms (inferred), plus the pool work of those views (not split by view).
The console renews them 30 times a second, so nothing is lost against it, on two conditions: the lighting keeps the matrix each
slice was drawn with (else shadows swim), and the slice's clear is left out with its draws. A moving thing's shadow in those
slices trails by up to 16.7 ms. Which slice is nearest the camera was not established. The title has no switch for this in the
code read.

## Small or rejected

| Change | Thread ms a frame | Verdict |
|---|---|---|
| leave out the title's cache line write-back (memory is coherent here) | 0.4 by samples, 1.8 at most | exact; under the 2 ms bar alone, take with other patches |
| parallel loops in 4 slices for 8 | ~1.5 (model) | measure first: 37 places read the count, a body with a fixed 8 would lose work |
| simulation at 30 | 3 at most of what is identified | rejected: seen moving at 30 |
| not binding, listing or writing again what did not change | 0 | rejected: no work command of the recorded frame is in a list identical to another; the title sends only dirty groups; root constants change at 99 % of draws; the matrices of the last frame are reused already |

## The largest cost on the recorders is ours

22.6 ms a frame of recorder thread time is spent in faults on pages the layer guards, 15 of it in waits of 2 ms and more (flight
record of the same run). No patch of the title spares a write it has to make. The holder of the lock is not found: a fault span
that carries its address would name it.
