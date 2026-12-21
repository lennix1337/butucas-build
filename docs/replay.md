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
| `--merge-barriers` | joins barrier calls with no work between them |
| `--buffers vram` / `sysmem` | all buffers in the card's / the PC's memory |
| `--only-buffers <what>` | with `--buffers`: only the buffers all of these match: `name=<text>`, `min=<bytes>`, `max=<bytes>`, `seen=No`, `Cached` or `Combined`, `id=<a>..<b>`, or `!` and one of them (repeatable) |
| `--listing 3..7` | only writes the frame's buffers and those lists' commands |
| `--one-submit` | accepts only a capture with one recorded submission; merging several is refused because the replay does not reconstruct buffer state decay |
| `--only 3..7` | runs these lists; of the others only barriers |
| `--no-merge` | copies of what the CPU wrote also overwrite the card's own results (below) |
| `--skip-shader <text>` | leaves out what runs pipelines with the text in their name or DXIL hash (repeatable) |
| `--shaders <folder>` | takes shaders from the folder where it has them: `<hash>.dxil`, by the hash the runtime names the title's shader by (a pass of ours: its own DXIL hash); with `--compare --shaders-b <folder>` a second set, turn by turn with the first |
| `--require-shader <16hex>` | require an exact override in every pipeline that names this shader, in each supplied shader arm; refuse missing files, absent shader hashes and PSO failures rather than timing a fallback (repeatable) |
| `--retranslate <folder>` | only writes that folder: the capture's shaders translated by this build with the `VICTORY_*` switches of this run (`--view-limit`, `--raw-views`: the view heap's null slot and where raw views start, as the capture's shaders have them) |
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
  ray tracing, render passes, enhanced TEXTURE or unknown barrier groups, predication, stream output,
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
