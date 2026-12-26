# The title's job pools: who pushes, what runs, and the instrument that names it (23 December 2026)

No game run. The title's code through the decompiler, and the samples of the trace of 1/12 (three frames a sample). Addresses, lists
and the new title facts are outside Git (the index of the notes on the title's code, "Job pools").

## What pushes jobs (read)

- Three push calls (one job, a list, an array) with 129 sites in 107 functions, each listed with its condition.
- Most jobs are closures: 2,132 named tasks in 381 builder functions (86 of them parallel loops) and 304 plain closures. The names are
  32-bit hashes that match no string of the image.
- How many a frame cannot be read from the code, but for fixed fans (5 to 13 jobs) and slices: many parallel tasks are cut in 8, a
  constant written once. One stage kicks its jobs in batches of 200 (50).

## What the jobs are (estimate)

Pool samples that reach a job by the worker's frame or by code only it reaches: 51 %. Of 90 thread ms a 32.6 ms frame:

| kind | ms seen | how sure |
|---|---:|---|
| filtering and building draw items (a vector filter with compaction, then the item build) | about 4 | code read |
| recording a pass's draws on the pool | about 3.5 | code read in part |
| loops over entities (update, visibility) | about 3.5 | inferred |
| frame write-back of cache lines | 0.3 | code read |
| audio, on pool threads | 0.3 | inferred |
| reached but not identified | about 8 | |
| not reached | about 44 | |

## What this PC does not need

| question | answer |
|---|---|
| polling something that is late here | no job found that polls a fence of the card. Closures always answer "done". Four kinds can answer "again": an item not ready in a pass's traversal, a busy try-lock, an object's state, and a few not read. In the trace the put-back path has no sample: the hook counts them |
| results the layer throws away or makes again | none found in the pools: the title's culling decides what we draw |
| copies we copy again | the cache write-back (useless here, memory is coherent): some 0.4 ms of the pools, at most 1.8 of all threads, left as before |
| work sized by the console | 8 and 5 workers on 16 logical processors, parallel loops in 8 slices, fixed fans, a batch of 200. None of it takes thread time out by itself |

No cut is built: in what was read, none has a model of 2 thread ms or more. That is not a statement about the pools: about 52 of the
90 ms are not reached or not identified, so the question is open again after the run.

## `VICTORY_JOB_TIMES=1` (off by default, not run in the game)

Two calls of the title go through `victory_gpu::job_times`:

- the workers' one call of a job;
- the task graph's one call of a node's body. A named task is a node, and the job the worker sees for it is the same function for every
  task: it enters an executor that runs the body and then, in the same call, each successor that became ready. The trampoline jobs end
  the same way. Without this second call all named tasks print as one row and a chain is charged to its first job (found in review,
  read in the code).

With the frame-rate line it prints, a frame: calls, time each and in all, the share on a processor (one call in 16), re-queues, the 40
dearest. A row is a task's body, or a job's function with the function its closure calls. Time is a row's own: a body run inside a job
or inside another body is taken off the outer row, so the row of the job that stands for a task holds the executor's own work (the
waits on successors, their push). The share on a processor is of the whole call, bodies inside it included.

Limits:

- A parallel task's own body only pushes its jobs; their work is in the trampoline's rows, under the function the closure calls.
- A thunk that is not in the facts prints as itself. A dear row that names a few-instruction thunk is a fact to add.
- Jobs whose function is not a trampoline print as `-> 0x0`: the first address is then the job itself.

Cost: about 36 ns added to a call with an empty body (one run of a temporary test, 10 million calls, other builds beside). A job that
stands for a task pays twice. What a game's frame pays follows from its count of calls, not known yet.

The places are new title facts, not in `title.toml`: a local title folder holds them (the note says how to make it).

The one run: a `quick-diag` or release build at the player's settings, `VICTORY_JOB_TIMES=1`, `VICTORY_TITLE_DIR_DEV` at the local folder (the launcher passes that one on),
the log at `victory_gpu=info`, one minute of gameplay. The log must say `job times: installed`. Not in the same run as `VICTORY_PROFILE`
(the caller's frame in a stack is then the hook).

Checked: clippy (`quick-diag`, with and without diagnostics), `cargo xtask policy`, and a temporary test, not kept, that patched a
made-up worker and executor with the loader's own write and ran them: a job, a body inside it, a successor through the closure thunk, a
plain-function thunk and a trampoline's closure came out with the right names, each with its own time (10, 20 and 30 ms spun, read back
within 0.01 ms).
