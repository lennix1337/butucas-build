# Recording a frame and running it again

A diagnostics build can write down one frame's D3D12 work (what the host
layer sends to the card, and the memory it reads) and run it again without
the title, to see where the card's time goes and to try changes in seconds.
Code: `crates/victory-gpu/src/replay`.

## Recording

Off unless `VICTORY_RECORD` is set. Build with
`cargo build --locked --profile diag -p victory --features diagnostics`.

| variable | meaning |
|---|---|
| `VICTORY_RECORD=<folder>` | on; the capture goes to `<folder>\capture-<n>` (outside the repository) |
| `VICTORY_RECORD_AT=<seconds>` or `f<frame>` | when: seconds after the device was made, or a number of presents. Unset: only the trigger file |
| file `<folder>\go` | when it appears, the capture starts (always watched) |
| `VICTORY_RECORD_FRAMES=<n>` | frames to capture (1) |
| `VICTORY_RECORD_STREAM=1` | off by default. No whole copy of each CPU buffer: a hash per 4 KiB page (8 bytes) tells what changed, and write-combined buffers are read through one reused 256 MB read-back buffer. Same files, same format. Needs a `diagnostics` build and `VICTORY_NO_WATCHDOG=1`: the capture stands the title still longer than the 30 s watchdog allows. Measured once (run rec1202c, 2/12): 72 submissions, 25.7 s standing (card contents 14.5 s, CPU changes 10.9 s), 576 staging trips, 1,150 MB of changes, memory held |
| `VICTORY_RECORD_ON_DROP=card\|any` | off by default; diagnostics build with `VICTORY_RECORD` set. The first 5 s window the perf-drop line (`E-GPU-PERF-DROP`, `frames.rs`) calls bad, whose cause is the card (a thread in a `waiting for the card` phase; `1` is the same) or any cause (`any`), writes the `go` trigger file, so the replay gets the frame that was bad. The line names the folder (`recorded=`). One capture per process, which stands the title ~25 s |
| `VICTORY_RECORD_ALWAYS=1` | record lists from the start: needed only if notes say lists were not recorded (a title that submits old lists again) |

At the time given, lists are recorded for a few frames, until a frame's lists
were all recorded; the next frame is captured: everything sent to the drawing
queue between two presents (the first may be the swap chain's own work for
the frame before). One capture per process. At the frame's first submission
the card is drained and its memory copied out; before each later one the card
is drained again and what the CPU changed is written. The title stands still
meanwhile. `frame recorder: the frame is captured` in the log and `frame.bin`
in the folder mean it is done; `failed.txt` that it failed.

While the recorder is on, the up queue (`VICTORY_UP_QUEUE`, on by default) is
forced off, and the log says so once at info. Its copy lists are on a queue
the capture lacks, so a replay found our buffer as it stood at the frame's
start, and the scatter pass wrote where stale pairs said (capture of 2/12:
72,453 of 122,606 pairs outside the buffer they write): the card was lost.
With the queue off the recorded frame has those copies on the drawing queue.
A capture taken with the queue on cannot be replayed whole: take it again.

**Read `notes.txt`**: everything that could not be recorded is listed there
(and in every replay's report). Only the line with the totals, waits of the
drawing queue and lists of another queue (the relay's copies) are expected.

UAV clears of integer or float values are recorded with both descriptor
handles, the resource, values and rectangles. Enhanced `Barrier` calls keep
GLOBAL and BUFFER groups in their original order, including every sync and
access scope, buffer resource, offset and size. A replay device must support
enhanced barriers; they are not replaced with legacy barriers.

Older captures that report omitted UAV clears or enhanced `Barrier` calls
are refused before a replay device is made: the missing commands cannot be
recovered from their files. Enhanced TEXTURE and unknown group types are also
refused, even if their first use preceded the captured frame, because their
layout changes are not tracked. `--listing` and `--flow` can inspect these
captures without running the card. Take a new capture after support for each
missing method is present.

Enhanced groups remain in the lists kept by `--only` or `--until` and are
included in barrier timings. `--no-barriers` removes only legacy UAV barriers;
`--merge-barriers` does not join legacy calls across enhanced groups. Clamp
batching leaves lists with enhanced barriers unchanged, preserving their
access scopes and resource references.

Measured on a made-up frame of a title's size (12,000 resources, 1.5 million
views, 30 submissions, 40,000 calls): a frame takes 3-10 ms more with the
recorder on, the capture stands still for 5.4 s and is 9 GB (8 GB of the card's
memory at 2.3 GB/s, 1 GB the CPU wrote). The recorder holds a copy of the
memory both sides see that the frame reads, and 1 GB or more of read-back
buffers, until it is done.

Before allocating snapshot staging or newly seen CPU buffer baselines, the
recorder checks available physical memory and commit. Write-combined buffers
need both a baseline and readback storage; packing and committed alignment are
included in the estimate. At least 2 GiB must remain for the running title.
With `VICTORY_RECORD_STREAM=1` the check counts only the hash tables and
the one staging buffer (read from the code; the one measured run did not run
out of memory). The log line `frame recorder: stream:`, also written when
the capture fails, gives the tables, bytes compared, bytes read through
staging, the trips, the time in the CPU changes, the longest submission and
the time since the first one.
Insufficient memory ends the capture with `failed.txt` and lets the title
continue. This is an admission check, not a reservation against allocations
from other threads. A directory without `frame.bin` is incomplete even when
large contents or delta files were already written.

**The title's queues.** Every host list runs on the drawing queue, so a capture also has two files that say what the
title meant: `queues.txt` (a line a submission, a character a list: `c` its compute queue, `d` another, lists of the
layer among them) and `deps.txt` (a line for each wait of a title list for a memory value: the waiting list's
submission and place, then, if an earlier list of the capture writes the value, that list's). They are not written
when lists are not cut at their waits (`VICTORY_CUT_WAITS=0` and the like): leave those unset. The frame replays the same without
them (`r1219b` has none). The title's queue waits for fences are not kept (none was seen in a frame). The price is some
0.1 ms in each frame that is recorded (343 lists, made-up notes, `quick-diag`), against a capture that stands for
seconds; nothing before the lists are recorded, and without `VICTORY_RECORD` one test of a flag a submitted list.

## Ray tracing

A frame recorded with host ray tracing on replays with it (`replay/rays.rs`). The build that records has to have it on:
`VICTORY_RT_HOST=1` (`play-defaults.txt`) and an executable with the replacement pack (`VICTORY_REPLACE_PACK_DIR` at the
build). Without them the run says host ray tracing is off and the capture has no rays. With them `notes.txt` says how
many top and bottom levels stood at the frame's start, to hold against the layer's "structures alive"; a capture without
that line has no rays. The capture keeps:

- the build and copy calls of the captured lists, addresses by buffer and offset;
- the structures that stood at the frame's start, in D3D12's serialized form (`structures.bin`, listed in `rays.bin`
  with the buffers in the structures' state). The layer says on each list what it builds (`record::structure`); the set
  follows the lists as they run, so the capture reads only structures the card has built;
- views of structures, and the words of upload memory that hold their card addresses: the instance pass's tables, which
  the layer names as it records the pass (`record::addresses`). The replay writes its own addresses there and in the
  serialized top levels.

Before the capture nothing is read: the cost while the recorder waits is a note of address and size for each build. A
capture without `rays.bin` (rays off, or older) opens as before. What cannot be kept (a geometry that is not triangles,
instances given as pointers, a copy that neither clones nor compacts, an address in no buffer, a build on a queue other
than the drawing one) is said once (`E-GPU-REPLAY-RECORD-RAYS`), written in `notes.txt`, and the replay refuses the
capture. The replay also refuses when it cannot make a structure buffer, or when a top level that a view names and the
frame does not build again names a bottom level the capture has not. Other top levels with such names are old ones or
are built again, and the report says how many.

In the replay the structure buffers are committed whole (the live ones are mapped where used: in a run of 19/12, 500 MB of
arena with 25 MB mapped), so a frame with rays takes more card memory than live; the report's memory line says whether
the budget was passed. The structures are deserialized again before each loop (not between the runs of `--diverge`). The
driver that serialized them has to be the one that replays. With `--timing detailed` the builds are kinds of their own
(`ray tracing builds`, `updates`, `top levels`, `structure copies`); the layer's passes over their inputs are named
`host ray tracing: ..`, and the programs that trace are dispatches like any other.

Checked with a constructed scene (`tests/replay_rays.rs`, also under the debug layer), not with a recording of the title:
a real one has to show that its structures serialize and come back, that the frame's programs read nothing the capture
misses (the written bytes and the picture), and how much card memory and time it takes.

**The upscaler is not in a capture** (DLSS records by the driver's own calls, which no hook sees). A replay of a frame taken
with it presents the upscaler's output of before the capture, whatever the frame's programs write: the picture checks
nothing, so compare written textures. A capture made by a build with `record::upscaled` (24/12) says so in its notes
([findings-turn-proof](findings-turn-proof-2026-12-24.md)).

## The same question of live frames

`VICTORY_CARD_PASSES=<folder>` (`ab` and diagnostics builds, off; not beside `VICTORY_RECORD`; `replay/passes.rs`) stamps the
running game: a timestamp after each draw, dispatch, indirect execution, copy, clear, barrier and ray tracing build of the first
`VICTORY_CARD_PASSES_FRAMES` (4) of every `VICTORY_CARD_PASSES_EVERY` (150) frames, DLSS as one command, written to
`<folder>\passes-<pid>.tsv` with the pipelines' names. The frame number beside a submission is the title's count of frames
begun when it was sent, not the card's frame (the card runs behind): a reader cuts a frame from one DLSS command to the
next (a file without DLSS has no such mark) ([slow-card-frames](findings-slow-card-frames-2026-12-24.md)). Rays, DLSS and the holes between lists are in it (each hole also holds the resolve of the list before it, so it is a ceiling), which a replay of a
rays-off recording is not. The other frames pay the hooks' look alone. A list recorded before a burst has no stamps and its
frame is not whole: a reader counts it out (the file says how many per submission). An `ab` build (`--features ab`) is the
player's build with its counters, so the gaps between lists are near the player's; a diagnostics build translates lists at
twice the cost. In a replay (diagnostics builds) the switch stamps the replayed frame the same way (`--loops 1`), to hold
against `VICTORY_REPLAY_STAMPS`; the file then also holds the replay's own restoring lists.

## Running it

    victory replay <folder> [--loops 5] [--timing detailed] [experiments]

`<folder>` is the one given as `VICTORY_RECORD` (its last capture) or a
capture. Each loop puts back what the one before changed and sends the frame
without waiting between submissions. Reported, from timestamps on the card:
the frame (first list's start to last list's end), each submission, copies
that stand for what the CPU wrote between submissions (not the title's cost),
and gaps. With `--timing detailed`, each command: sums by kind and the
costliest pipelines with the names the runtime logs and their DXIL hashes
(blake3). A command's time is from the end of the one before to its own end:
draws overlap, so it is a share of the list, not a cost alone; the extra
timestamps cost a little too. The picture goes to `replay.png` and is compared
with the presented one.

| switch | does |
|---|---|
| `--compare` | runs the frame unchanged and with the experiments turn by turn, and prints the difference |
| `--skip-clamps` | no argument clamps and no barriers of their scratch buffers; draws read arguments kept from a first run |
| `--batch-clamps` / `--batch-clamps 2` | argument clamps in batches, as `VICTORY_INDIRECT_BATCH=2` / `=1` does |
| `--skip-hash-passes` | no compare/rehash passes over card buffers |
| `--hazards` | (reads the capture only) how many of the title's waits sit between commands that touch no resource in common, by a reach of `--flow-slots` slots from each place a root constant names: a bound, not a scheme (findings, "claude/barrier-proof") |
| `--dispatch-census` | CPU-only adjacent direct dispatch census, full recorded root arguments and per-submission descriptor versions; every barrier and intervening work call blocks the pair. Whole bound heap reach and shared placed heaps overestimate hazards; indirect GPU argument values and shader independence remain unproven. No pair is admitted for fusion. |
| `--ei-census` | CPU-only census of runs of `ExecuteIndirect` calls one call could stand for (a command signature may carry root constants, root views and vertex and index buffers in each record, and a table as a heap index in a root constant): run lengths when only constants may differ between neighbours, plus views and vertex and index buffers, plus tables, plus (not possible in one execution) the pipeline; with records anywhere or at a constant step; every reason a pair is not one run, which of them are our layer's (inferred), the record size in dwords, the root signatures' dwords and a reordering bound that is not sound. No device; claude/ei-runs |
| `--args-census` | runs the frame once with a copy of each `ExecuteIndirect`'s count word and first records (up to 64) taken between two global enhanced barriers just before it, and says how many run nothing (a zero count of groups, vertices or instances) by kind of work, by title frame (the presents), by signature, by pipeline and by argument buffer, against the first record of the same place at the start of the frame; the first 60 executions one by one. The buffers' own states are not touched. claude/replay-true |
| `--no-barriers` | no unordered-access barriers |
| `--two-queues` | a bound of async compute: the lists the title meant for its compute queue (`queues.txt`) run on a compute queue, the others on the drawing queue, in the order of the capture, with a fence for each wait for a memory value that a list of the other queue meets (`deps.txt`). A wait whose writer is not known waits for everything sent before it to the other queue. The copies that stand for the CPU's writes wait for every compute list before them, and the compute lists after them wait for the copies: without that the card hung once. A compute list also waits for the drawing queue's lists before it in its own submission (the layer's copies and state changes, which no title wait knows). The state changes a compute queue cannot do go to the drawing queue (counted in the notes, with the waits). Refused without the two files, for a capture that misses a list (its waits are missing with it), and with `--upcopies`, `--pixel`, `--one-submit`, `--wait-lists` or `--pace`. Compare every written texture with the one-queue run's (`frame.py NAME --b arg=--two-queues --outputs`) and run it once with `--debug`: neither the picture nor equal textures prove the order, because a list that runs too early reads what the buffer held at the start of the frame, which in a still scene is nearly the same. On a recording of 2/12: 15.7 ms against 17.25 (that recording is no longer on disk) |
| `--skip-compute-queue` | a bound: the lists of the title's compute queue run only their barriers (same two files). The picture changes |
| `--merge-barriers` | joins barrier calls with no work between them |
| `VICTORY_REPLAY_X=<words joined by +>` (environment) | leaves out or changes one kind of command, for a bound; `marks` names every run of waits and of work for a GPU trace; `noalias` and `aliascast`: the layer's copies between two host textures of one title memory left out, or made as the layer makes them since 22/12. `solo` waits after every compute dispatch, to time each alone (dispatches with no barrier between them overlap, and their stamps stand at the end of the longest). `latefill` moves the layer's copies of constants behind the list's own write of their source, for a capture made without `VICTORY_CARD_FILL_ORDER`: such a capture carries the fault (turning, with rays, the world's light probes are traced several times over), so time cuts on top of this word ([findings](findings-probe-life-2026-12-24.md)). `omit=<file>` leaves out the commands the file names, a line `<list> <command>` each (what a pass is worth and whether anybody reads it). The words are listed at `xcut` in `replay/play.rs`; `x2`, `x3`, `onlyc`, `onlyg`, `cp`, `later`, `fixargs` and `stats` (work commands issued again, for the ceiling of overlap) at the head of `replay/play/times.rs` |
| `VICTORY_REPLAY_JOIN=all\|ours\|into` (environment) | neighbouring recorded lists of a submission played as one host list, the state of a new list set where each began: all of them; only neighbours that bind no pipeline; each list that binds one with those before it. `VICTORY_REPLAY_JOIN_WAIT=1` puts a full wait where a boundary was. With `--compare` the unchanged frame and the joined one run turn by turn in one process |
| `--buffers vram` / `sysmem` | all buffers in the card's / the PC's memory |
| `--only-buffers <what>` | with `--buffers`: only the buffers all of these match: `name=<text>`, `min=<bytes>`, `max=<bytes>`, `seen=No`, `Cached` or `Combined`, `id=<a>..<b>`, or `!` and one of them (repeatable) |
| `--listing 3..7` | only writes the frame's buffers and those lists' commands |
| `--one-submit` | accepts only a capture with one recorded submission; merging several is refused because the replay does not reconstruct buffer state decay |
| `--only 3..7` | runs these lists; of the others only barriers |
| `--no-merge` | copies of what the CPU wrote also overwrite the card's own results (below) |
| `--skip-shader <text>` | leaves out what runs pipelines with the text in their name or DXIL hash (repeatable) |
| `--shaders <folder>` | takes shaders from the folder where it has them: `<hash>.dxil`, by the hash the runtime names the title's shader by (a pass of ours: its own DXIL hash); with `--compare --shaders-b <folder>` a second set, turn by turn with the first |
| `--require-shader <16hex>` | require an exact override in every pipeline that names this shader, in each supplied shader arm; refuse missing files, absent shader hashes and PSO failures rather than timing a fallback (repeatable) |
| `--retranslate <folder>` | only writes that folder: the capture's shaders translated by this build with the `VICTORY_*` switches of this run (`--view-limit`, `--raw-views`: the view heap's null slot and where raw views start, as the capture's shaders have them). Beside each `.dxil` an `.iface` (what the host binds for it) and last `translation.txt` (host, switches and the programs written, each with its code's digest; it and an `ab-result.txt` there are removed first): a running game takes such a folder in and compares it ([measuring.md](measuring.md), `VICTORY_AB_SHADERS`) |
| `--retranslate-target <16hex>` | with `--retranslate`, translate only the specified exact title shader hashes; fail if a requested container or translation is missing (repeatable) |
| `--index-identity <slot>` | with shaders made by `--retranslate --index-tables <slot>` given as `--shaders-b`: every view heap shows at `<slot>` an index buffer whose word k is k, so those shaders read the same views through one more load: the picture must be the same, the difference is the load's card time. A slot the capture uses is refused and a free one is named |
| `--no-restore` | leaves what a loop changed, and makes no copies to restore from (of a capture that does not fit in the card's memory with them) |
| `--pace <ms>` | a wait after each submission sent: the card stands idle between them, as in a game that prepares the next one |
| `--awake` | keeps the card's clocks up (`VICTORY_CARD_AWAKE=1`) |
| `--breadcrumbs` | the system's breadcrumbs (`VICTORY_D3D12_DRED=light`) |
| `--debug-layer` | D3D12's debug layer; its errors in the report |

Use the median of several loops; the first is slower. An experiment that
leaves out waits or work can draw another picture and, with wild data, lose
the device: save work in other programs first. Do not run the title at the
same time.

For a targeted shader experiment, use fresh external directories with just the
selected override files, the same translator build and host/ABI settings, and
`--require-shader` for each target. The replay records the admitted override's
full BLAKE3 and number of pipelines; detailed timing labels still identify the
recorded shader, not the replacement bytecode. Reverse the arm order in a
second run: both PSO sets are compiled before timing, but driver caches and
clock drift are not controlled by replay. The compare path does not start the
`--awake` helper. Inspect the memory budget and the per-loop picture hashes.
Each final PNG and exact recorded-byte comparison now belongs to its own arm's
last readback, not the final execution of the shared player. The report counts
exact recorded-byte matches per loop, including non-RGB components; missing
or truncated rows cannot count as matches. With `--image`,
the first arm has `-unchanged.png` appended to the stem. Shared debug/merge
notes are labeled combined A/B, not attributed to either arm. GPU timestamps
are not native gameplay frame times; an equal result does not prove that the
driver generated the same ISA or performed a particular optimization.

## Pipelines kept on disk

A new executable does not compile the frame again. Two things do that:

- **The replay keeps what it compiles** as pipeline libraries in `<lab>\psocache`, for every executable, worktree and
  agent (`replay/psocache.rs`). A pipeline is named by all its description holds and by the digest of its DXIL, so a
  comment in the translator or a rebuild compiles nothing, and a set of shaders compiles its changed programs once, for
  everyone. The report says `pipelines so far: <n> loaded from those kept on disk, <n> compiled and kept`.
  `VICTORY_REPLAY_PSOCACHE=0` turns it off (every pipeline is left to the driver), `=<folder>` moves it. At most 1 GiB
  (the frame of `r1219b` is 147 MB), the longest unused go first. Not used under `--debug-layer`.
- **One path for every build** (`scripts/lab/runner.py`, used by `frame.py` and `lab\pass\pass.py`): the driver's own
  cache goes by the executable's path, so the build is copied to `<lab>\psocache\runner\victory.exe` and run there
  (under that name the card's line and `capture.sh` see a replay and wait for it).

Measured 22/12/2026, RTX 4070 SUPER, the 1,425 pipelines of `r1219b`, with other agents building on the PC:

| The replay's pipeline step | seconds |
|---|---|
| a new path, nothing kept (every new build before this) | 226 |
| a new path, the pipelines kept | 9 to 18 (42 once, with every processor taken) |
| the one path, other bytes than the run before, kept | 0.7 |
| the same executable again | 0.4 to 0.8 |

In one turn of the card with the PC at its busiest, both the kept pipelines at a new path and the driver's own at a warm
path took 13 to 15 s, so under that load the sub-second figures do not hold (the store is 350 MB to read; that it had
left the file cache is inferred, not measured). Picture and card time are the same either way (blake3 equal; 27.2 ms
kept, 27.05 and 27.21 compiled).

A new path is not free even with the libraries: the driver does some work again for what another path compiled (64 s of
processor in all; a mesh pipeline 80 to 110 ms, a compute or vertex one 10 to 16) and writes 330 MB of its own store for
that path. So run a build through `frame.py`, `pass.py` or `runner.run`, not from where it was built. The first run of an
executable without the kept pipelines (built before 22/12) at the one path compiles all of them once.

What the driver's cache goes by, from forty compute programs that were never compiled before (13 ms when warm, 1,640 to
1,980 ms compiled): the same path with the file's bytes changed was warm; another name in the same folder, or the same
name in another folder, compiled anew. A pipeline library holds the code itself (25 KB a program here): it loaded under a
name never seen at 4 ms a program, also after the maker's two caches (`D3DSCache`, the driver's `DXCache`) were moved
away. A pipeline loaded from a library is not one the driver then finds when it is made without the library (150 s at the
same path): the two caches do not fill each other. Root signatures with static samplers write the samplers' places in the driver's table into the code, so those places
are part of such a pipeline's name.

## A resident replay

    victory replay <capture> --serve <folder> --buffers vram --only-buffers name=submission

loads the frame once and then answers requests, so that a comparison of sets of shaders costs the pipelines that differ
and the loops, not the load. One does not start it by hand: `lab\pass\pass.py ab` (outside the tree) starts
`lab\pass\replayd.exe` when it is needed and asks through `scripts/lab/resident.py`; the protocol is at the head of
`apps/victory/src/serve.rs`, the runner is `replay/play/resident.rs`.

What it keeps: the lists of the last 8 arms, and the pipelines those name, each by its whole description and the bytes
of its shaders (a new set asks the driver for its changed programs only). Pipelines no kept list names are let go after
each request: with every set ever asked for held, the process stood at 17.5 GB of private memory. What a request answers, per arm: the time of each loop, the
command times (the stamps files `pass.py` makes its tables of), the picture's hash of each loop, and after each of the
last two loops the hash of every level, slice and plane of every texture the frame's shaders write. A texture says
nothing when the reference writes it differently in its two loops, or when the player's baseline was ever seen to
write it otherwise (`lab\\pass\\varies.json`, kept by the player's programs, capture, replay and driver: a new
baseline starts over, and the verdicts of its first two runs are marked `?`: an unchanged set read 6 and then 19
textures as different in those, and none in the six runs after). The others are the same as the reference's or
differ; one that only the set writes differently from loop to loop differs and is named so, since a race the change
brought looks exactly like that. Some textures vary only now and then, so a count of one or two is not evidence: ask
again with `-m`. Multisampled textures are not read back. Exactness of buffers is not looked at: for that,
`frame.py --outputs` or `--images`.

It holds some 9 GB of the card's memory and leaves, giving all of it back, when: a game (`victory run`/`play`, or a
`victory*.exe` whose command line cannot be read) or a capture (`capture.lock`) starts, looked for every second; with the
frame held, a process of any name appears that replays a recording (the client waits for it and asks again); the first in the card's line is not one of its askers
(a ticket not named `serve ..`); a run fails or the card is lost; ten minutes pass with nothing to do; `pass.py stop` or `frame.py` asks.
The next request starts a new one. Its name is not `victory*`, so the line does not count it as a game. Its log is
`lab\serve\server.log`, why it last left is `lab\serve\left`.

The options of an arm are those of `victory replay` (`--no-barriers`, `--skip-shader`, `--wait-all`, ..), and the words
of `VICTORY_REPLAY_X`. Not in it: `--buffers` and the other load options (the server's own), `--skip-clamps`,
`--batch-clamps`, `--compare`, `--require-shader` and the other `VICTORY_REPLAY_*` variables: a replay of its own
(`pass.py -e <exe>`, `frame.py`).

**Measured** (22/12/2026, `rec\r1219b\capture-1`, the player's baseline and one set of 15 of the dearest programs, from
the command to the table): 4 to 5 s for a set the server has kept or whose programs the driver has compiled before;
22 s with the machine busy and the programs new to the driver (14.5 s of it the compile of 22 pipelines); 12 to 16 s
for the first request after a start; 0.1 s from the ledger. The same comparison as one process took 15 s on a quiet
machine with the programs compiled before, 25 s new to it, 148 s with the machine busy. Three requests of the player's
programs against the same programs under another digest: 1 or 2 textures told as different (a 1x1 one in each),
deltas of +0.06 to +0.14 ms. The middle half of an arm's loops spread 0.07 to 0.3 ms on a quiet machine and 0.8 to
3 ms with all processors busy compiling. From a game appearing to the card's
memory free: 5 s, noticed after 0.65 s, the rest the system ending the process. Its times are some 0.8 ms a title frame
under those of `VICTORY_REPLAY_SETS`, which never kept the card awake; the differences between sets agree (-1.65
against -1.66 to -1.72 ms).

**Another executable** is needed only when the replay itself changes. `--identity` prints a hash of the sources that run
and time a frame (`apps/victory/build.rs`); a change of the translator does not change it. To put a new one in: build
`--profile quick-diag -p victory --features diagnostics`, `pass.py stop`, copy `victory.exe` to
`lab\pass\replayd.exe` (and `scripts/lab/resident.py` beside `pass.py`), and warm it outside the line: the first
request of a new executable compiles the frame's 1,425 pipelines, which the server does before the card is taken.

**The ledger.** Every run of `pass.py ab` that measured something is a line of `lab\pass\ledger.jsonl`: when, the
capture, the replay identity, the driver, each set's digest, words and options, the numbers and their spread, the
tables. What is digested is what runs: the sets (and a `-e` executable) are copied to `lab\pass\snap` when asked for,
so that a `rtr` or a rebuild while the request waits in the line changes nothing. Not written: a set whose middle half
of the loops spreads over 0.3 ms (something else was at work), a set no pipeline took a program of, and the whole run
if either is true of the reference.

A request is answered from the ledger, at once and said so, when **one** run holds all of its sets against the same
reference with loops enough: a delta is never taken between runs. The answer is the newest such run, with how many
runs of each set the ledger has, the lowest and highest of their deltas and, where their texture verdicts disagree,
in how many they differed (`-m` measures again and adds a run). `pass.py log <text>` lists what was measured, by name,
set, words, options or digest.

### Lists recorded too soon after a load

A list keeps the code its pipelines had when it was recorded. At an executable path the driver has not finished, it
compiles every pipeline again, better, on its own threads ("D3D Background Thread"), also a pipeline only loaded from
disk. It does that for minutes, at idle priority, so a busy PC gives it little and a process that ends takes the rest with
it. Lists recorded meanwhile read the dearest mesh pass at 1.87 to 1.98 ms, against 1.47 once those threads were quiet
(`docs/findings-driver-tiers-2026-12-22.md`). So:

- The replay records no list before those threads are quiet (two 1.5 s windows), after any pipeline it compiled or
  loaded (`Player::settle_driver`), and it raises them from idle to the process's own priority for that
  (`hurry_driver`). After ten minutes it gives up with an error rather than record.
- The resident replay says `settled` in each answer. A ledger set without it, so every one from before 23/12 and those
  of an older executable, answers no later request (`resident.early`); `pass.py log` marks it.
- A process at a finished path waits 3 s for this. At an unfinished one it waits for minutes, which is why that work is
  done before the card is asked for.

### Pipelines made late

`VICTORY_REPLAY_LATE="<point> <folder> [word..]"` (a process of its own) makes a set's pipelines at a chosen point of the
replay, optionally after other sets were recorded or run, and runs them turn by turn with the recorded ones; its points
and words are at the head of `replay/play/late.rs`. What it found: [driver tiers](findings-driver-tiers-2026-12-22.md).

Past some 255 MB of compiled code recorded with ([late game](findings-late-game-2026-12-23.md)) the threads do nothing for a new one, so the wait ends at once and says `settled`
with the first code in place. The resident replay avoids it: it makes every arm's pipelines before any list, and is
started again for a set it has not loaded.

## Warmed outside the card's line

    victory replay --warm <folder> [--warm <folder> ..] --warm-lock <file> --buffers vram --only-buffers name=submission <capture>

makes the frame's pipelines as recorded and as each folder changes them, waits for the driver's better code of them, keeps
them (`<lab>\psocache` and the driver's own cache) and ends. Nothing of the frame goes to the card, so it runs while
another has the card's turn; the run that follows loads instead of compiling. Before this, sets with hundreds of new
programs were compiled in the card's turn: one request held the line 14 minutes with the card idle.

- It has to run from the path that measures, since the driver keeps its code by the path: `replayd.exe` itself, or the
  one path of `runner.py`.
- One such process at a time (`<lab>\warm.lock`, released when its holder dies). It never waits: it ends when a game or a
  capture runs or starts, or another warms. From the `runner.py` path it is a `victory.exe`, and `capture.sh` waits for
  every one of those to end, so one that stood for a capture would hold both. `resident.warm` waits instead and starts
  it again. Askers take turns before they start it (`<lab>\warm`). It runs below normal priority, the driver's threads
  too.
- It gives up when no processor of the PC has stood idle for the driver's threads in 15 minutes, and the asker ends it
  after 30 in all. Nothing is kept in `psocache` then: a library takes the code a pipeline has when it is stored, and
  that is the first. The run that follows compiles in the turn.
- The capture is the last word, so that no guard takes the process for a replay on the card. The card's line leaves out
  the lock's holder (`frame.py`, `game`), and `capture.sh` waits for the holder to end. A `frame.py` or `capture.sh` from
  before this does not know the holder: at the `runner.py` path the first waits for the whole warming.
- The asker's side is `resident.warm_first`: it warms when more than `FEW` programs may not be finished for that path,
  driver and capture, and notes them and their sets when done. Those are the programs no note has and, of a set never
  noted as a whole, those the player's set does not hold as they are: a pipeline joins programs, so a set that only
  combines measured ones has new pipelines and no new program. Fewer are compiled in the turn, as before, except where
  nothing is noted for the path, driver and capture (a new driver or recorded frame): the frame's own pipelines are not
  finished there either.

Measured 22/12, other builds on the PC:

| sets against the player's baseline | card held, compiled in the turn | card held, warmed first | outside the line |
|---|---:|---:|---:|
| two sets of 1,359 programs, 386 of them new | 266.9 s | 20.3 s | 255 s |
| two sets of 17 programs, under `FEW` | 23.6 s | 20.7 s | none |

Both tables were the same within the noise (0.06 to 0.23 ms a title frame) with the same picture. The warming process
took 2.6 to 3.1 GB of memory at the most. A whole new path (1,435 pipelines) took 413 s, about half of it compiling and
half waiting for the driver (750 s of processor).

## A translator idea (no `victory.exe`)

A change of `victory-shader` needs no new program: `xlate` (`crates/victory-xlate`) is `--retranslate` alone, the same
code and the same bytes (1,359 programs of the frame compared, 22/12), and building it compiles the translator, the
tool and a link. It touches no card and its name keeps it out of the card's line.

```
cargo build --locked --profile xlate -p victory-xlate --features diagnostics
xlate <capture> <folder> --view-limit 999999 [<16hex> ..]     # no hash: every program; switches: VICTORY_* variables
```

`lab\pass\pass.py rtr SET -w <your worktree> [KEY=VAL ..] [HASH ..]` does both with the player's switches, then
`pass.py ab` puts the set against the frame. Build `victory` only to change the layer itself.

Two files beside the capture's `containers` spare what was done before (delete one to have it done again): the programs
no file of the title holds (`not-found.txt`, else most of a minute of searching each time; searched for again when a
file of the title is added, removed or changed, and not written by a search that could not read one) and what each
program took to translate (`costs.txt`, the longest go first; one alone takes as long as all the others on their processors).

## What draws a pixel

    victory replay <folder> --pixel 1234,567 [--of 1280x720] [--lists 40..80]

runs the frame once with copies of the texel under the point after every
command that can change it, and names each command that did with its pipeline
(id, name, DXIL hashes) and the values before and after: draws with their
targets (where the viewport has the picture's shape), dispatches and draws with
the textures of the picture's shape shaders may write at that time, copies,
resolves and clears. `--of` is the size of the picture the point was read from
(a screenshot's). The commands are numbered `<list>:<command>` as in
`--listing`, `--slots` and `--looks`.

| switch | does |
|---|---|
| `--pixel <id>[.<sub>]:<x>,<y>` | a texel of one texture instead (repeatable, both kinds) |
| `--depth` | depth targets too: the whole target is copied after each draw |
| `--targets-only` | no textures of unordered access: fewer copies |
| `--split <list>:<command>` | the draws of that indirect call one by one, each named |
| `--lists 40..80` | only these lists are looked into |

A texture that was changed by what is not looked into is reported as "changed
unseen". Copies of 3D textures' targets are of the slice drawn to.

## A recipe for visual bugs

For a picture fault that shows in play (speckle on faces, a wrong colour on an
arm, a black view): record the frame once, then ask the replay which pass
writes the bad pixel and which shader makes the fault. `scripts/capture/visual-bug.sh`
wraps the steps (captures go to `<data dir>\rec\<name>`, never the repository).

1. `bash scripts/capture/visual-bug.sh arm <name>` prints the lines to play with
   the recorder armed: `set VICTORY_RECORD=<data dir>\rec\<name>&& Play-VIctory.cmd diag`
   (or `-More @{ VICTORY_RECORD='...' }` on `scripts\play-foxhound.ps1 -Build diag`).
   It needs the diagnostics build.
2. With the fault on screen and still, `bash scripts/capture/visual-bug.sh go <name>`
   from another terminal. That makes the `go` file, the one trigger there is (no
   key and no menu entry). The title stands still about 5 s. `check <name>` reads
   `notes.txt` and `failed.txt`.
3. `look <name>` runs the frame once and writes `look.png`; read the pixel `X,Y` of
   the fault in it (a screenshot of another size: `--of WxH` is passed on).
4. `pixel <name> X,Y` runs `victory replay <capture> --pixel X,Y --bound-slots 8`.
   Per command that changes the texel it prints the pipeline (id, name, DXIL
   hashes), the texel before and after, and what the command had bound:
   the targets, root views, the first slots of each table, and the slots its root
   constants name (bindless places), each with view format, dimension, swizzle
   (`rgba` is identity), and the resource's dimension, size, mips, format
   (`BLOCK-COMPRESSED` for BC1-7) and layout, then the root constants as words.
   A pass in `R8G8B8A8` where `BC7` was meant, a swizzle that is not identity,
   or a constant that names the wrong slot show here. Whether the title's data
   was BCPack before the loader decoded it is not in the capture (the card sees
   BC blocks): check that with the bcpack oracle outside the repository.
5. `skip <name> X,Y` runs it again once per shader hash that wrote the pixel with
   `--skip-shader <hash>`, and prints the last value of the texel and a picture
   (`skip-<hash>.png`) for each: the shader whose removal removes the fault makes it.

`--bound-slots 0` leaves the bound text out. `all <name> X,Y` does 4 and 5. Not run
against a real capture yet: the printing is unit tested on made-up values
(`play/bound.rs`) and the script's parts are as the replay's own switches.

## Runs that differ

The same set reads up to 0.5 ms apart from one process to the next: [measuring.md](measuring.md), "Before believing a difference between shader sets".

Shaders that give out places with atomics (the title's culling) give other
ones in every run. The host layer brings such results to title memory and
sends 64 KiB pieces of it up again, so the recorded copies hold the recorded
run's results. Put over a replay's own, lists and what points into them are of
two runs, and things are drawn from other things' lists. So copies of what the
CPU wrote leave alone words the card has written in this run (`merge.rs`; the
report counts them). `--no-merge` runs the copies as recorded.

| switch | does |
|---|---|
| `--wait-all` / `--wait-lists` | a full wait after every command / each list sent alone and waited for: if pictures still differ, waits are not what is missing |
| `--diverge [runs]` | runs each list this often from the very same memory, finds the first commands that make different memory of it, and says what differs (same values in another order: places given out); contents go to `diverge` in the capture |
| `--diverge-picture [runs]` | from each list on, runs the rest this often from the same memory: where the pictures start to agree, what lies before decides. `--lists 76 --commands 0..900 --step 8` goes into one list |
| `--diverge 10 --lists 76 --draws <text>` | each draw of the pipelines named, alone, this often: how many outcomes, and what it reads |
| `--watch <id>:<offset>:<bytes>` | which lists (with `--lists`: commands) change those words |
| `--slots <list>:<command>` | the heap slots its constants name |
| `--check-written` | that everything the frame changes is put back |
| `--upcopies` | runs the frame twice: which words the copies of the CPU's sides of card buffers bring that the card holds another value of (those the card wrote alike in both runs are the ones to look at), and which pieces shaders wrote that were not declared as written. The live check is `VICTORY_UPCOPY_CHECK=1` (`host/upcheck.rs`) |
| `--flow <lists>` | what the dispatches (`--flow-draws`: draws too) have bound: pipeline, root arguments, heap slots their constants lead to; no device is made |
| `--images <folder>` | runs the frame once and saves the textures its shaders write (or `--texture <id>[.<sub>]`, repeatable) as pictures, with least, mean and greatest values; `--raw`: the values too; of a buffer named, its bytes |
| `--until <list>:<command>` | nothing but barriers after that command |
| `--dump <text>` | the DXIL of the pipelines named, in `shaders` |

The `--diverge` family runs the recorded copies without the merge.

## Limits

- Not recorded, but reported when used: reserved (tiled) resources, bundles,
  ray tracing by state objects (`DispatchRays`), render passes, enhanced TEXTURE or unknown barrier groups, predication, stream output,
  shading rate, newer creation methods
  (`CreateCommittedResource1` and on).
- Not kept: contents of multisampled textures, of textures in memory the CPU
  sees, and of texture levels over 256 MB; resources of other queues' work.
- Texture states come from the barriers seen. A resource that overlaps the
  one last used (aliasing) is taken as without contents.
- Addresses in memory are not rewritten: indirect arguments with addresses
  (vertex buffers, root views) are reported, and would be wrong. Descriptors
  and root arguments are.
- Views replaced during the frame get a heap of their own per submission in
  the replay (64 MB for two million views).
- Upload heaps become custom write-combined ones in the replay, as the card
  writes what the CPU wrote.
- What the CPU changes in memory both see is taken before each submission, by
  pages of 4 KiB, of what that submission reads of it (all of a buffer that a
  descriptor names). Pages the card wrote there are part of it: they count as
  copies, and set the card's own results to the recorded ones.
- The card's clocks are the system's: other programs on the card change the
  times.

Tests: `cargo test -p victory-gpu --features diagnostics` (`tests/replay.rs`
runs a small program and compares every byte; `VICTORY_TEST_D3D_DEBUG=1` adds
the debug layer) and `tests/replay_big.rs` (`--ignored`).

`VICTORY_REPLAY_SETS=<folder>[|<words>];..` compares up to five sets of shaders (and words of `VICTORY_REPLAY_X`) from one load of the frame, the
order turned each loop; `VICTORY_REPLAY_STAMPS=<file>` keeps every loop's stamps as `<file>.<set>.<loop>`. `lab\pass\pass.py ab` drives it.

`VICTORY_REPLAY_SAMPLERS=point` draws a frame recorded before 22/12/2026 with the title's heap point samplers as the layer makes them now (they were
recorded as anisotropic at 1, which is linear). On `r1219b`: 8 or more samplers change and not one pixel of the picture.

A pipeline refused with the shaders given is named with its error (`E-GPU-REPLAY-PLAY-SHADER-REFUSED`; `--debug-layer` says why). One is expected with a
whole set of `r1219b`: the water program, which the recording made with its replacement and so with another root signature.

**One mesh pass has two speeds (22/12): the driver was not done.** The dearest mesh pass of the street frame (256
commands) read 1.45 or 1.9 ms with the very same programs and nothing compiled in the run. Nothing compiled does not mean
finished driver code: a process that only loaded its pipelines could still record the first one ("Lists recorded too soon
after a load"). Since the replay waits, twelve starts of
one set read 1.43 to 1.50 ms in eleven and 1.54 in one. Compute (`cs`) repeats to 0.05 ms.
