# The title's own threads (22 December 2026, claude/cpu-title)

No game run. Ryzen 9800X3D. Sources: the samples of a trace of 1/12 (title threads, self time), the A/B phase lines of
19/12 (thread time by thread), the title's code, benches.

## Why the console's processor was enough

The console runs this title at 30 frames a second (a 33.3 ms tick). The launcher patches its rate to 60
(`VICTORY_FRAME_INTERVAL_MS=16.667`), so the same work a frame has half the time. The title alone does hold 60 here
(p95 16.9 ms with no draw and no dispatch); the layer's work beside it does not.

## Where the title threads' time goes

137 thread ms a 32.6 ms frame (19/12). The split is the 1/12 samples' shares applied to it: an estimate.

| group | threads | ms | what the samples say |
|---|---:|---:|---|
| job pool 0 | 8 | ~68 | the title's jobs; flat, no function above 1.3 % of the group |
| recorders | 5 | ~25 | the title's draw walk, flat (top: 4.4 %); 27 % is our code |
| job pool 1 | 5 | ~22 | draw item build (4 %), heap allocation; flat |
| one thread of audio filters (inferred) | 1 | ~12 | the title's filters; 34 % is our code |
| render thread | 1 | ~6 then | the fence wait, parked since (`VICTORY_FENCE_PARK=1`) |
| others | | ~4 | |

By kind: the title's code 69 %, kernel (wake and wait) 16 %, our code 12 %.

## What this PC does not need, item by item

| work | on the console | here | state |
|---|---|---|---|
| views the title makes: 11,700 placed, 5,400 constant a frame | 32 bytes written inline | a device method of ours: about 190 and 46 ns | **cut: 88 and 24 ns** (below) |
| list calls, 45,000 to 60,000 | packets written inline | our methods write words | `claude/cpu-lists-rest` |
| write-watch faults, heap statements | none | on title threads | `claude/cpu-hooks` |
| cache write-back (`clwb`, four title functions) | needed | runs as written, useless (memory is coherent) | left: 0.27 % of the title threads' samples are in it (trace of 1/12), about 0.4 ms of 137; reading the lines again is then cheaper (1.2 against 2.3 ns, same core) |
| Opus decoding | hardware | ours, 2.3 ms (samples of 3/12) | a decoder twice as fast saves 1.1 ms: not built |
| convolution (reverb) | coprocessor | ours, under 1 ms (samples of 3/12) | not built |
| fence wait | spins | parked | done before |
| recorders bound to processors 8 to 12 | five processors | on this PC two and a half cores for five threads | widened before, flat three times with the card as the wall; `VICTORY_PLACEMENT=title` does nothing on 8 cores (it wants 14). The run with the processor as the wall was never made (findings, `VICTORY_TITLE_SPLIT`) |
| 4 KiB pages | 2 MiB | | rejected before: privilege, write watch, views of 64 KiB |

## Built: the views the title makes

Every placed view hashed its whole shape (114 bytes, `SipHash`), looked it up under the views' lock and rebuilt the
stored shape to compare; every view added to one count all threads share (read by diagnostics builds only) and took
`SHADER_HEAPS`, one lock word for all threads.

- The thread remembers the numbers of the shapes it made (`descriptor/seen.rs`). Exact: a shape keeps its number for
  the run.
- The count is made in diagnostics builds only.
- `SHADER_HEAPS` is the sharded lock: a reader takes its own thread's line.

Bench `descriptor/made_bench.rs` (the real device methods, five threads, 18,000 shapes in the registry, 600 of them
asked for), eight rounds of alternating runs of the two executables, other builds running beside; thread ms a frame,
median of the eight (lowest to highest). Each call is followed by about 0.45 us of other work, timed alone and taken
off:

| views a frame | before | after |
|---|---:|---:|
| 11,700 placed | 2.24 (2.15 to 2.44) | 1.03 (1.00 to 1.47) |
| 5,400 constant | 0.25 (0.24 to 0.25) | 0.13 (0.13 to 0.19) |
| **sum** | **2.49** | **1.16** |
| sum at 1,500 shapes asked for | 2.85 | 1.55 |
| sum at 6,000 shapes asked for | 2.81 | 1.93 |

**About 1.3 thread ms a frame less on the title's threads**, nearly all of it the remembered shape numbers: the count and
the sharded lock alone give no clear gain at this spacing. With the calls back to back (no work between) the same
executables give 2.91 and 1.06, and 0.41 to 0.11 for the constant views: five threads that do nothing else collide on
the shared lines far more often than a title does (17,100 views in a 32 ms frame, one each 9 us a thread). How many
shapes a frame asks for is not counted in a game, and the title's own work between two views also turns the caches over,
which the bench does not. What it does to the frame is not measured.

## The job pools, about 90 ms of the 137 (not named yet)

A worker (`sub` at the pools' entry) calls each job from one place. What the trace of 1/12 can say (73,628 samples of
the pool threads):

| question | answer |
|---|---|
| which job | only 3.9 % of the samples have the worker within the three frames the trace's cache keeps: it cannot say |
| one hot function | none: the largest is 1.0 % of the samples (the draw item build) |
| jobs that answer "not ready" and are put back, again and again | no sample under the worker's put-back path; the queue's push is 0.16 %: not a cost |
| the job's function pointer | often a general lambda trampoline: the function it calls is the second name needed |
| the pools' kernel time | set event 4.2 %, wait 4.5 %, with the trace's own stack walk inside them |

Full stacks need no hook (read in the code, not run): the layer's own sampler
(`VICTORY_PROFILE=<from>,<to>,<ms>,<file>`, diagnostics builds) walks 40 frames of the 28 busiest threads, and the title
is mapped as a real module with its unwind tables. `D:\VIctory-data\tools\jobs-by-function.py`
groups such a file by the job and by what it calls, in thread ms a frame (addresses in the notes outside the tree;
tried on a made-up file only). One run of a `quick-diag` build at the player's settings names the 90 ms.

## Placement of the recorders

Nothing built. `VICTORY_TITLE_RECORD_WIDE` is the switch for the run that is missing (the processor as the wall).
Placement moves thread time between processors; it takes none out.

## Open

- The table ring of `VICTORY_NATIVE_R2=2` has one lock and one cursor for the five recorders (10,900 calls a frame):
  under 1 ms by count (inferred). A block a thread would take it away.
- Recorders: one physical core each. Needs the run at the processor's floor first.
- 137 ms with draws against 98 without (another run): not explained. Our threads beside them on the same cores is the
  guess (inferred).
- For `claude/cpu-hooks`: our code on the pool threads calls `NtProtectVirtualMemory` (0.52 % of their samples) and
  `NtQueryVirtualMemory` (0.32 %) in the trace of 1/12.
