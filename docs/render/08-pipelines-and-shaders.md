# Pipelines and shader translation

Part 8 of the map of how a frame of the title is rendered by this layer.
Other parts: [01-frame-and-threads.md](01-frame-and-threads.md), [02-recording.md](02-recording.md),
[03-descriptors-and-constants.md](03-descriptors-and-constants.md), [04-memory-copies.md](04-memory-copies.md),
[05-submission.md](05-submission.md), [06-landing.md](06-landing.md), [07-textures.md](07-textures.md),
[09-present-indirect-rt.md](09-present-indirect-rt.md), [10-tools-and-debugging.md](10-tools-and-debugging.md).

Checked against the tree on branch claude/fps30-integ (1/12). Anything marked "inferred" was read from
code or comments but not seen in a run. Nothing of the game is quoted here: no shader hashes, no captured
bytes (docs/asset-policy.md). Where a hash is needed, use the logs.

## 1. What it is for

The title gives us pipeline states made for the console's GPU, with shaders that are GFX10 machine code
inside a DXBC container. The host is a PC card. This part turns each title pipeline into a host pipeline:
it translates every console shader to DXIL (shader model 6.6), builds a root signature of our own from
what the translation reads, and makes the host pipeline state on worker threads, not on the title's.
It also keeps the results on disk (translations and the host's pipeline library) so that a warm start
finds them, and decides what to do with a draw whose pipeline is not ready.

The hard part is not the translation of one instruction. It is that the title creates some 85,000
pipelines while loading, draws with a few thousand, and a first world frame wants over a thousand
new ones, while the title's own watchdog ends the run after 30 s of one frame.

## 2. Where it sits

Input, from the title:

- Device methods, called on the title's loading threads (table slots in `device.rs`):
  `pipeline.rs::create_graphics` (plain description), `pipeline.rs::create_compute`,
  `pipeline.rs::create_compute_x` (extensions ignored), `pipeline.rs::create_stream`
  (pipeline-state stream: the one that keeps graphics state), `pipeline.rs::create_derived_graphics`.
- The console's two "pieces" methods (0x218 compute, 0x1c8 graphics), which take loose pieces in title memory:
  `device.rs::unknown_pipeline` (the slot function) calls `pipeline/pieces.rs::compute` and
  `pipeline/pieces.rs::graphics` when `VICTORY_PIPELINE_PIECES=1`.
- List methods, on the recording threads: `list/thin.rs` calls `pipeline.rs::ask_ahead` when the title binds a
  pipeline; `list.rs` calls `pipeline.rs::bound` (logs "first bind").
- Draw time, on the threads that translate lists: `pipeline.rs::host_pipeline` from `draw.rs::prepare_inner`
  (draws and mesh dispatches), `draw.rs::dispatch`, `draw.rs::dispatch_mesh`, `draw.rs::execute_indirect`.

Output, to the rest of the layer:

- `pipeline/host.rs::HostPipeline` (pso, root signature, per-stage binding table): consumed by `draw.rs::bind`
  (sets the root signature and pipeline state, fills user data and root views; see 03) and by the indirect and
  replay code.
- `Translated` (per shader, `pipeline.rs`): used resources, `TablePlan`, `stores` flags; read by `draw.rs` and
  `picked.rs`.
- Files in the cache folder: `<cache>/shaders` (translations) and `<cache>/pipelines` (library files and lists,
  section 4).

Offline entry points (apps/victory): `translate.rs::precompile` (`victory shaders`), `warm.rs::run` and
`warm.rs::into_library` (`victory warm`), `main.rs` `Command::Preload` (`victory preload`: shaders, then warm, then
library), `translate.rs::run` (`victory translate`, validation and census).

Translator, in victory-shader, in the order a shader goes through it (`emit/mod.rs::translate`):

1. `dxbc.rs` / `dxil.rs` / `native.rs::native_programs`: parse the container, unpack the GFX10 code, root layout and
   used-resource tables (the bitcode is not the source of truth; the machine code is).
2. `gfx10/`: decode instructions by following control flow.
3. `spill.rs::build` and `ir.rs`: SSA form, one instruction per instruction, EXEC and SCC explicit; spilled user-data
   tables rewritten into registers.
4. `structure.rs::structure`: lane masks become per-lane booleans, wave-wide branches become per-lane branches,
   guards for vector instructions are proven or kept.
5. `resource.rs::track`: trace every descriptor and scalar-memory address back to root parameters.
6. `io.rs::raise`: pixel inputs and interpolation, vertex outputs, exports (`pos`, `param`, `mrt`, `mrtz`), compute ids.
7. `emit/mod.rs::emit` -> `emit_masks` -> `emit_forms` -> `emit_in_forms` -> `emit_in_forms_plain` ->
   `emit_program` -> `emit/lower.rs::lower`: instruction lowering to DXIL (`emit/bitcode.rs` writes LLVM 3.7 bitcode,
   `bitcode/opt.rs` cleans it, `emit/container.rs` wraps it with signatures, PSV0 and the container hash).
8. Result: `emit/mod.rs::HostShader`.

## 3. Threads

Who runs what:

| Thread | Does | Takes |
|---|---|---|
| title's loading threads | the create_* calls: `Pending::new` (hashes, `left_out` test), `known::note` (book), `make::early`; for pieces also reads title memory and hashes it | `SHADERS` map lock (`shader_keyed`), `QUEUE` lock (`start`), `BUILDER` lock for builder stages |
| title's recording threads or our thin list threads (`VICTORY_THIN_THREADS`, see 02) | `ask_ahead` at bind; `make::ready` at draw (may wait) | `QUEUE`, `DONE` condvar, `SPENT[..]` budget locks |
| pipeline workers `victory-pipelines-<i>` | pop `QUEUE`; `Pending::make` -> `HostPipeline::new` -> translation (`Shader::translated`) -> shader cache -> library -> driver compile | `QUEUE`, per-shader `OnceLock`, library locks (below) |
| screen workers (same names, last of the first block) | only passes over the screen (`Kind::Screens`) | `QUEUE` |
| extra workers (boost) | anything, only while `boosted()` and 4 GiB of PC memory free | `QUEUE` |
| slow extras `victory-pipelines-slow-<i>` | only slow early pipelines, only while nothing is requested | `QUEUE` |
| `victory-code-sweep` | every 15 s drops host code unused for 30 s (`pipeline.rs::sweep_code`) | `SHADERS`, each shader's `code` mutex |
| `victory-library-save` | writes the open library file at 60 MB/s and the lists (`library.rs::write_out`) | `saving` (write side while serialising) |
| `victory-library-trim` | lets the mapped library's pages go (`library.rs::trim`) | none |
| `victory-known` | flushes the book to disk every 2 s (`known.rs::flush`), only with `VICTORY_PIPELINE_BOOK=1` | book lock |
| `victory-programs` | builds the book's program index once, ahead of the title's first pieces call (`known.rs::prime`), only when pieces are on | `OnceLock` of the index |
| presenting thread | `failures.rs::presented` writes failure summaries | `REASONS` |

Worker count (`make.rs::worker_count_for`): `VICTORY_PIPELINE_WORKERS` (1 to 64) or two thirds of the logical processors,
2 to 16; three quarters, 2 to 8, on a PC with limited RAM (`residency::limited_host_ram`). Plus `SCREEN_WORKERS` (2)
when `screen_budget` is not zero. Plus extra workers (processors minus workers minus 2, at most 6). Plus
`VICTORY_PIPELINE_SLOW_WORKERS` threads, at most processors minus workers minus 4 (none on limited RAM). All are
started once, on the first pipeline that needs one (`make.rs::workers`; log line "pipeline workers").

Priority: workers run at `THREAD_PRIORITY_LOWEST`, one step up (below normal) while `boosted()` (a draw waited 100 ms
or more in vain, or found the frame's budget spent, within the last 3 s). Screen workers are always below normal.
`VICTORY_PIPELINE_LOWEST=0` puts all at below normal.

Who waits for whom:

- A draw's thread waits for a worker, on the `DONE` condvar, within a budget per frame (section 5, step 9). It never
  makes the pipeline itself, with the exceptions in section 7.
- Two threads that want the same pipeline: `Pending::make_with` lets one build (flag `building`) and the other waits
  on `made` or `failed`. A panic in the build is caught and the pipeline is refused (`None`).
- Two threads that want the same shader: `Shader::translated` is a `OnceLock`; the second blocks until the first finishes
  the whole translation.
- Library: no global lock (`VICTORY_LIBRARY_LOCK=1` brings it back). Loads of one name are serialised by one of 64 locks
  (`same_name`). Stores take `saving` shared; the serialising part of a save takes it alone. A store that finds a save
  under way pushes its pipeline to `LATER` and returns (`VICTORY_LIBRARY_STORE_LATER`, on by default), so a worker
  never waits for a save; what is left in `LATER` at process end is lost and made again next run.
- The structure builder (section 7) makes its whole set of stages at once, so one dispatch can wait for all of them.

## 4. Data

The lists of programs and tables this part keys on come from the title folder (`victory_core::title`, `VICTORY_TITLE_DIR`), not from the tree; without it the feature is off.

Where the bytes are, in order:

| Place | What | Moved by |
|---|---|---|
| title memory | the console container (or, for pieces, code + metadata + packet + state pieces, apart) | read once at creation: `pipeline.rs::copy` (stream, plain) or `pieces.rs::read` via `host::read_there` (pieces) |
| our PC memory | `Shader.container` (the whole container, kept for the run, one per distinct content, shared by `SHADERS` keyed by BLAKE3) | creating thread |
| our PC memory | `Shader.code`: the translation's DXIL, kept 30 s after its last pipeline (`CODE_KEPT`), then dropped if a cache exists and re-read from it | `keep_code`, `sweep_code`, `Shader::dxil` |
| disk | `<cache>/shaders`: one entry per (translator build + settings, container) in `victory-pipeline`'s content-addressed `Cache`, our own encoding (magic `VSH2`) of `HostShader` | `shader_cache.rs::host_shader` (worker), atomic write |
| disk, mapped | `<cache>/pipelines/host-pipelines*.bin`: the host's pipeline library, segments of at most 128 MB, mapped read-only | `library.rs::pipeline` load; `save` writes the open segment |
| driver / card | the compiled pipeline state; root signatures; sampler tables in the sampler heap tail | `CreateGraphicsPipelineState` and library loads on workers; `SamplerTail::fill` (CPU descriptor writes) |

Nothing of a pipeline moves per frame: a draw only sets the pipeline state and root signature (see 03 for the
bytes that follow: user data, root views). The only per-frame data of this part is the queue state and counters.

Main structs:

- `pipeline.rs::Pipeline` (repr C, `packet` at +0x10 asserted): the object the title holds. `shaders` (its stages' `Arc<Shader>`),
  `host: Arc<make::Pending>`, `builder` (one of the ray-tracing structure builder's compute stages), `bound` (first bind logged).
- `pipeline.rs::Shader`: `stage` (vertex, pixel, domain, hull, geometry, compute, amplification, mesh), `hash` (16 hex of the
  BLAKE3, the name in logs), `container`, `translated` (OnceLock of `Translated`), `code` (DXIL, see above), `ambient`
  (role in the indirect-light stand-in), `program` and `stock` (only for pieces: the title's own program hash and the
  logged hashes of its stock containers, from the book).
- `pipeline.rs::Translated`: `host: HostShader`, `threads` (compute group size), `used` (console resources read),
  `tables: TablePlan`, `stores` / `stores_by_address` (can store to buffer memory / through raw addresses; decided from the
  decoded code, true when the code does not decode), `picks`.
- `emit/mod.rs::HostShader`: `dxil`, `user_data` (dword index -> root slot, root type, dword), `samplers` (console words) and
  `static_samplers` (decoded), `root_cbvs` / `root_srvs` / `root_uavs` (title root parameter indices, bound as `b/t/u<i>` in
  `ROOT_CBV_SPACE`), `root_indexed_views`, `table_reads`. Binding scheme in the header of `emit/mod.rs`: user data
  at `b0` in `USER_DATA_SPACE`; descriptors by `ResourceDescriptorHeap[]` / `SamplerDescriptorHeap[]` at the console's index,
  so the host heaps keep the title's order.
- `make.rs::Pending`: `shaders`, `graphics: Option<Box<GraphicsState>>` (None for compute and plain), `queue_state`
  (NOT_QUEUED, EARLY, REQUESTED, MAKING), `made` (OnceLock<Option<HostPipeline>>; None inside means refused), `building`,
  `failed`, `key` (32 hex: hash of stage names, shader hashes and `GraphicsState::describe`: identifies the title pipeline
  across runs; keys the early list, slow list and book), `screen` (pass over the screen or opening-scene producer), `compute`,
  `left_out` (reason string: never made), `first_use` (frame and ms of first draw in the last run), `asked_ms` / `queued_ms`
  (for `skip_wait`).
- `host.rs::GraphicsState`: the stream's state (blend, rasterizer, depth, input layout, formats, topology, strip cut, samples,
  depth bounds) read by `GraphicsState::read` subobject by subobject. Console topologies 19 (rectangles) and 32 (quads) map
  to triangle type on the host.
- `host.rs::HostPipeline`: `compute`, `mesh`, `pso`, `root` (one root signature per pipeline), `stages: Vec<Stage>` (vertex or
  mesh first, then geometry, pixel last; or the compute stage), `slots` (vertex buffer slots read), `inputs`, `rects`
  (has the rectangle geometry stage), `over` (interface-composite blend shape), `name` (shader list for reports).
- `host.rs::Stage`: `user_data: Option<(root param, dwords)>`, `root_cbvs` / `root_srvs` / `root_uavs`
  (title root parameter, our root parameter), `samplers: Option<(root param, tail offset, count)>`.

Root signature layout (`host.rs::HostPipeline::new`, `root_signature`): version 1.1, flags
`CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED` and `SAMPLER_HEAP_DIRECTLY_INDEXED` (plus input-assembler flag for graphics). Per stage, in
order: root constants (user data, with the stage's shader visibility; mesh stage visibility for mesh), root CBVs
(as root descriptors), root SRVs and UAVs (as one-descriptor tables by default, so the view's size bounds the reads;
root descriptors with `VICTORY_ROOT_SRV_DIRECT=1`; our own strides/memory/arena/faults slots always stay root descriptors),
then the sampler table or the static samplers. A stage with a sampler table skips its static samplers; the blocks
live in the tail of the sampler heap (`SamplerBlocks`, shared by equal runs, `VICTORY_SAMPLER_SUBRUN` also by sub-runs).
The root signature's bytes are part of the library name, so any change to this layout invalidates the library.

Pipeline kinds made (`HostPipeline::new`): compute; vertex (+ geometry) + pixel; mesh + pixel (mesh pipeline from a
state stream, triangles only, `DispatchMesh(x,1,1)`; refused when the host has no mesh shaders or SM 6.6); rectangle
pipelines get a geometry stage of ours (`emit/rect.rs::rect_list_gs_with`) behind the title's vertex shader. Refused with a
warning logged once per reason (`host.rs::refuse`): domain, hull and amplification stages (only vertex, mesh, geometry, pixel
and compute are translated), a mesh with a geometry shader, a description with no kept graphics state (plain
`create_graphics`), no vertex or mesh shader. The module doc at the top of `pipeline.rs` still says mesh and geometry
get no host pipeline; the code does make them (stale text).

Files in `<cache>/pipelines` (and who writes them):

- `host-pipelines.bin`, `host-pipelines-<n>.bin`: library (`library.rs::save`, 20 s apart at most, `VICTORY_LIBRARY_SAVE_S`).
- `early-pipelines.txt`: line per title pipeline key with frame and ms of first request in the last run that drew with it
  (`library.rs::note_used` / `format_early`, at most 100,000).
- `slow-pipelines.txt`: keys that took at least `SLOW_MS` (1000 ms) to make in any run, with the longest time (`note_time`).
- `known-shaders.bin`, `known-pipelines.bin`: the book of every pipeline the title creates, append only, when
  `VICTORY_PIPELINE_BOOK=1` (`known.rs::note`). Hold the title's own code: stay in the cache folder.
- `pieces-untranslated.txt`: containers from pieces that did not translate, keyed by translator identity (location inferred:
  beside the library).
- `preloaded.txt`: marks a finished preload by fingerprint (`warm.rs::mark_preloaded`).
- Not ours: the driver's own pipeline cache (D3DSCache, keyed by program path), which makes a second compile fast.

Cache identity (what makes an old file unusable):

- Translation entry key = `shader_cache.rs::build` (BLAKE3 of: `VICTORY_TRANSLATOR` = hash of the translator's sources, set by
  build.rs of victory-gpu; loop limit; `group_sync`; the values of the long list of switch names in `build`; the switches that
  are on; `shader_opt`; `host_settings` = widest host wave, view heap limit, raw-view base, RDNA flag, index tables) plus the
  container bytes. Any new switch that changes the DXIL must be added to `build` (or its value must be in the container
  bytes, as the pieces flags are), or a run is served translations made without it.
- Library entry name = `library.rs::name` = BLAKE3 of kind, serialised root signature, each stage's DXIL and the state
  description. The host also refuses a library of another adapter or driver.
- Early list and slow list are keyed by `Pending::key` (title containers + graphics state), so they survive a translator change.

## 5. Step by step

One title pipeline, from creation to a draw.

1. The title creates a pipeline. `create_stream` walks the stream (`subobject` gives each type's size; an unknown type stops the
   walk with a warning and keeps what was read), copies each shader with `copy` -> `shader_of` -> `shader_keyed`
   (BLAKE3 of the container; one `Arc<Shader>` per distinct content), and reads graphics state into
   `GraphicsState`. On the pieces path `pieces.rs::compute_made` / `graphics_made` do the same from the pieces
   (`graphics_parts`, `mesh_parts`, `state_phso`), after `kind_refused`, `rooted`, `refuse_untranslated` and the lists.
2. `pipeline.rs::hand_out`: `make::Pending::new` (key, `screen`, `compute`, `left_out`), `known::note` (book, if on),
   `make::early`, builder detection (`of_builder`), then the `Pipeline` object is returned. No translation, no host call.
3. `make::early`: if the pipeline is an opening-scene producer or the last run's early list has its key
   (`library::wanted_early`), it is queued at EARLY (REQUESTED for scene producers) with its previous first-use time. Slow
   ones (`library::slow`) go to the `slow` list. Order within a list: frame of last first use, compute before others,
   then time (`early_key`, `insert_early`); unknown last. Pipelines left out (`left_out`) are never queued. This includes
   the structure builder's stages unless `VICTORY_BVH_BUILDER=1` or `VICTORY_RT_NATIVE=1`. Recording still collects the
   builder's size queries; dispatch still applies the builder's all-or-none check.
4. The title binds the pipeline in a list. `list/thin.rs` calls `ask_ahead` -> `make::bound_ahead` (only with
   `VICTORY_THIN_PIPELINE_AHEAD=1`, only if workers run, and stops at half the backlog limit): queue eligible pipelines
   at EARLY, never a request.
5. A draw or dispatch is translated by a list thread: `draw.rs::prepare_inner` / `dispatch` -> `pipeline::host_pipeline` ->
   `make::ready`. Left out: counted in `LEFT_OUT`, returns None. First ask: `library::note_used` (so the next run starts it early).
6. `ready` -> `start(p, REQUESTED)`: the pipeline goes to one of three request lists, in this priority when popped
   (`Queue::pop`): `screen` (passes over the screen), `compute` (requested compute programs, `VICTORY_PIPELINE_COMPUTE_FIRST`),
   `requested` (material draws), then the early lists (`slow` entries as their time comes, limited to
   workers minus `VICTORY_PIPELINE_SLOW_RESERVE` at a time, and to 2 while free memory is under 4 GiB).
   Extra workers taking unrequested slow pipelines also yield to all three request lists, including compute.
7. A worker takes it (`next` -> `make_noted` -> `Pending::make` -> `make_with`): `HostPipeline::new`.
8. `HostPipeline::new`:
   a. kind checks (above); mesh needs host support;
   b. `Shader::translated` for every stage: `pipeline.rs::translate` calls `probe_view_limit` (opens the host if not
      open: the translation depends on the host's wave size and view-heap cap), parses the container, calls
      `shader_cache::host_shader` (cache hit, or `emit::translate` and write), derives `stores`, `threads`, `used`, `TablePlan`;
      a failure is logged at info once and counted in `failures.rs`; the pipeline is then refused;
   c. root signature from the stages' `HostShader`s (section 4);
   d. `Shader::dxil` for each stage (from memory, or re-read from the cache);
   e. state: `host_blend` (integer targets do not blend), depth bounds (pipeline made from a stream with depth-stencil1 when
      the host supports it, else a warning), input elements, rectangle geometry stage (refused by the host: made again without it);
   f. `library::pipeline`: name, then load from each library segment; on a miss, create (compile) outside every lock and
      store (or `LATER`). Pipelines with static samplers skip the library (`with_static_samplers`) because the driver's
      places for static samplers differ between processes. E_OUTOFMEMORY from the driver is retried 3 times, 150 ms apart.
9. Meanwhile the draw's thread, still in `ready`, runs `make::wait` if the pipeline is not made: it takes the budget that applies
   (compute with `COMPUTE_WAIT`: `wait_for_worker`, up to 10 s, outside any budget; confirmed first-scene passes with
   `SCENE_PIPELINE_WAIT=1`: a separate 10 s deadline shared by those passes in a frame, rather than a reservation
   by the first screen waiter; other screen passes: `screen_budget` 10 s; with
   `VICTORY_COMPUTE_WAIT_MS` its own; else `wait_budget` 500 ms a frame shared by all threads, or `cold_budget` for a pipeline
   not known to be cheap) and waits on `DONE`. Shared graphics waits normally use one deadline from the frame's
   first wait: a waiting thread cannot reserve the time away from another, and time between waits counts too.
   A delayed call from an earlier frame cannot restart the deadline. The original reservation is available with
   `VICTORY_PIPELINE_WAIT_DEADLINE=0`; `VICTORY_PIPELINE_WAIT_SHARED=0` retains the unreserved accounting.
   It gives up without waiting when: the backlog limit is exceeded
   (`VICTORY_PIPELINE_WAIT_BACKLOG`), the pipeline was first asked for longer ago than the budget, or the oldest requested one
   has stood longer than the budget (`skip_wait`, with `VICTORY_PIPELINE_WAIT_ONCE`). A wait of 100 ms or more, or an
   empty budget, calls `note_starved` (boost for 3 s).
10. Past the budget `ready` returns None: `prepare_inner` returns false and the draw is dropped for this frame (counted in
    `DROPPED`, the frame line says "dropped N without a host pipeline (M being made)"). The next draw of it finds the pipeline if
    it is made. A dropped dispatch or first-scene draw may never be redone. Dedicated scene waits still end after
    the 10 s deadline or worker failure, so a sufficiently cold pipeline can still leave the table unwritten.
11. Once made: `draw.rs::bind` sets the root signature and pipeline state and fills each stage's bindings from `Stage` (see 03);
    meshes go through `dispatch_mesh`.
12. When the workers drain (`make::drained`): the line "host pipelines all made" (if a batch of 10 or more) and
    `library::save(false)` (at most every 20 s, if something was added). At the end of the run `pipeline::save_pipeline_cache`
    saves at once.

Offline, before a run (`victory preload`, started by `Play-VIctory.cmd` as `preload --if-needed` unless `VICTORY_PRELOAD_AUTO=0`, or
by the F1 menu's PRELOAD SHADERS):

1. `translate::precompile`: every container found in the title's folder is translated into `<cache>/shaders` on all cores.
2. `warm::run`: the book's pipelines are made in two worker processes of many threads each (`CHUNK` 24, `HEAVY`
   2 GiB, `LONGEST` 900 s); a crashing compiler costs one pipeline (named in `warm-bad.txt`). Names are kept by driver and
   by the program's path, so a translator change costs only the pipelines whose shaders changed.
3. `warm::into_library`: the loading pipelines, the slow ones and every pipeline whose compile took 100 ms or more in step 2
   (`heavy-pipelines.txt`, `STORE_MS`) are stored into the library the game starts from (a pipeline no run drew yet but whose
   compile is long is a load, not a freeze of the frame's budget, at its first draw; the driver's own cache is capped and is no store for it) (sampler tails unbounded so
   every stage gets a table: `sampler_tail_unbounded`).
4. `mark_preloaded`: fingerprint of translator, settings, driver and the program's path.

### Wave64 to wave32 (the form choice)

Host wave size is set once at device creation (`host.rs` calls `set_host_max_wave`, `set_host_rdna`). On NVIDIA it is 32.
A console wave64 compute program with cross-lane code then runs as two host waves that exchange through LDS and group
barriers. `emit_in_forms_plain` tries forms in this order (each form that gives a wave other than 64 ends the search):

1. the program as it is (`emit_program`);
2. if it still needs 64 lanes, or has cross-lane code where not every lane runs: without early-outs, without skips
   (`ir::without_early_outs`, `ir::without_skips`);
3. exact local-wave form (each host wave as a wave of its own, only where the allocation idiom makes it exact:
   `lower::wave_local`), then "without skips, scalars followed" (`VICTORY_WAVE_DEEP_SKIPS`);
4. wave-wide branches (`widen`, two group barriers per branch) only for programs on the built-in kernel list
   (`WIDE_KERNELS`, the water volumetrics set) or with `VICTORY_WAVE_WIDE=1`;
5. approximate local waves (any mask), unless `VICTORY_WAVE_LOCAL=idiom`;
6. last resort wave-wide (`VICTORY_WAVE_WIDE_LAST`, off in the launcher);
7. jump threading of uniform diamonds (`emit/threading.rs`) and one more try; else "no wave32 lowering for this wave64 program"
   and the program's draws are dropped.

Before the forms, `emit_masks` retries a program refused for a wave-wide SCC branch with branches split per lane
(inexact: `VICTORY_SCC_WAVE`; `VICTORY_LANE_SPLIT=exact` refuses instead); `translate` retries once for first-half
interpolation pairs, lane masks used as numbers, `s_bfm_b64` (`VICTORY_SHADER_BFM64`) and a heap pair for pieces
(`VICTORY_PIECES_HEAP_PAIR`). `VICTORY_PAIRED_LANES=1` adds the paired form (both halves as banks in one 32-lane
thread; fewer barriers; off since foliage and hair vanished with it). `VICTORY_WAVE_WHY=1` prints every retry
and the reason it stopped. On a 64-lane host (AMD) the same programs keep their 64 lanes.

Programs known to translate only in a wave-wide form but too slow or wrong on a 32-lane host are left out at pipeline
level, not in the translator (`make.rs::left_out`): the water's tiled light (`VICTORY_WATER_LIGHT=1` runs it), seven
wave-wide heavy programs (`VICTORY_WIDE_HEAVY=1`), whatever `VICTORY_LEAVE_OUT` names, and two ray-tracing passes without the builder
(see `VICTORY_REFLECT_FIX`). Left-out pipelines are never made and are counted in the frame line ("left out on purpose").

`VICTORY_SHADER_PATCH=1` (off; hosts of 32-lane waves) replaces stretches of a program's GFX10 code before it is
decoded, by rules of the title's facts (`shader.patch`, `victory_shader::patch`). The decal heap's defragmentation
(both builds) walks its heap with one thread in place of a wave of 64, so it translates a lane at a time, with no
meetings of host waves, and runs (`shader.patch_runs` takes it off the lists above). The water's tiled light and
volumetrics get their shared min and max words written by every lane (thread 0 alone writes them in the title's
code, and a tile whose thread 0 is dry reads unwritten memory: the likely cause of the dark tiles); they stay wave-wide
and stay behind `VICTORY_WATER_LIGHT` / `VICTORY_WIDE_HEAVY`. Translations only: not run in the game, card time
not measured (a capture records no dispatch of a left-out pipeline, so no replay can show it).

### Samplers and exports, in short

- Immediate samplers: four console words -> `emit/sampler.rs::StaticSampler::from_words` -> static sampler `s<n>` in
  `SAMPLER_SPACE`, comparison flag set when the shader uses it for comparison; filter fixed up for hosts that cannot do
  anisotropic with point mip (`filter_for_host`). A stage with no room in the tail, or with an integer border colour a heap descriptor cannot say, stays static.
- Heap samplers: `SamplerDescriptorHeap[]` at the console's index; the descriptor side is in 03 and `sampler.rs`
  (address mode 7 and 8 as mirror-once with `VICTORY_SAMPLER_MODES_FULL`).
- Exports: `io.rs` raises `exp pos/param` to signature rows (`ISG1/OSG1/PSG1`, kept as the console container has them), pixel
  `mrt`, `mrtz` and discard at the `done` export. Mesh shaders: `PSG1` per-primitive outputs, primitive id and cull flags
  dropped. Geometry programs: `lower/geometry.rs` (straight-line only). Interpolation modes are set in `emit_program`.

Global flat-memory stores and atomics count as UAV writes when lowering a
console barrier; loads, scratch and LDS do not acquire that classification.
DXBC signature rows are bounded by their actual container part before allocating
the row vector, including packed semantics that share a register.

## 6. Switches

Reading styles (`switch.rs`, `ab.rs`): every switch below is read once, from the environment, into a `OnceLock`, except
that the macros `toggled!` (on unless `0`), `toggled_off!` (off unless set and not `0`) and `asked_for!` (on only when exactly `1`)
are live in builds with the `ab` or `diagnostics` feature when the name is listed in `VICTORY_AB`. Plain
`std::env::var_os` reads in a `OnceLock` can never be flipped live. Every translation switch in victory-shader is the plain kind
(that crate cannot see `switch.rs`) and is baked into cached translations, so it is compared run against run, never with
`VICTORY_AB`. The launcher clears every `VICTORY_*` of the shell first (set through `-More @{...}`). "Cmd" is
`Play-VIctory.cmd`; `apps/victory/src/play.rs::SETTINGS` holds a similar list for `victory play` (differences noted).

`VICTORY_WAVE_DEEP_REUSE=1` (off by default, read once) keeps the result of
the deep skip-form preparation for the last-resort retry of the same program
in the same proof scope. The diagnostic tracing route still prepares it
again, as before. Lowering also shares immutable program lookup tables
across missing-phi retries; no branch, guard or error decision changes.

Pipeline making and waiting (`pipeline/make.rs`, `pipeline.rs`):

| Switch | Cmd default | What it changes | Read |
|---|---|---|---|
| `VICTORY_PIPELINE_WORKERS` | unset (2/3 of processors, 2 to 16) | number of workers | once |
| `VICTORY_PHASE_WAIT` | unset (off) | the title is held at its render phase builder until no host pipeline is queued, 120 s at most (`title_races.rs`; needs the title facts `races.*`) | once |
| `VICTORY_PIPELINE_WAIT_MS` | unset (500) | per-frame budget a draw may wait for a pipeline; 0 = never wait | once |
| `VICTORY_SCENE_PIPELINE_WAIT` | 1 | confirmed first-scene and decoration producers wait on their workers within a separate, shared 10 s scene deadline; 0 uses screen/graphics wait rules | asked_for! |
| `VICTORY_SCREEN_WAIT_MS` | unset (10000) | same for passes over the screen; 0 = like the others, and no screen workers | once |
| `VICTORY_COMPUTE_WAIT_MS` | unset (0, off) | own budget for compute pipelines, capped 10 s | once |
| `VICTORY_PIPELINE_COMPUTE_WAIT` | 1 (also in play.rs) | a dispatch waits for its compute pipeline up to 10 s whatever the budget | asked_for! |
| `VICTORY_PIPELINE_WAIT_COLD_MS` | unset | budget of a pipeline no earlier run drew with | once |
| `VICTORY_PIPELINE_WAIT_SHARED` | unset (on; 0 = per-thread budget) | one budget for all threads | once |
| `VICTORY_PIPELINE_WAIT_DEADLINE` | unset (on with shared budget) | graphics waits share a deadline from the frame's first wait; 0 restores reservation | toggled! |
| `VICTORY_PIPELINE_WAIT_BACKLOG` | 64 | past this many queued, draws are dropped without waiting | once |
| `VICTORY_PIPELINE_WAIT_ONCE` | 1 | do not begin a wait that cannot end in budget; `=count` only counts; also turns on the "waits for host pipelines" line | asked_for! (wait) and once (line) |
| `VICTORY_PIPELINE_WAIT_SELF` | unset (off) | a draw makes a known-cheap library load itself | asked_for! |
| `VICTORY_PIPELINE_COMPUTE_FIRST` | unset (on; 0 = off) | requested compute before material draws | once |
| `VICTORY_PIPELINE_FIRST_USE` | unset (on; 0 = off) | early list in the order the last run first drew | toggled! |
| `VICTORY_PIPELINE_BOOST` | unset (on; 0 = off) | priority step and extra workers while the picture waits | once |
| `VICTORY_PIPELINE_EXTRA` | unset | number of boost workers (default processors-workers-2, max 6) | once |
| `VICTORY_PIPELINE_EXTRA_FREE_MB` | unset (4096) | free memory an extra worker needs | once |
| `VICTORY_PIPELINE_SLOW` | unset (on; 0 = no slow list) | slow early pipelines get their own list | once |
| `VICTORY_PIPELINE_SLOW_RESERVE` | unset (2) | workers kept for requested work | once |
| `VICTORY_PIPELINE_SLOW_WORKERS` | 8 | extra threads for slow early pipelines | once |
| `VICTORY_PIPELINE_LOWEST` | unset (on; 0 = below normal) | worker priority | once per thread |
| `VICTORY_PIPELINE_RESCUE` | 1 | re-make a pipeline whose worker ended, on a 4 GiB-stack thread; give up after two | once |
| `VICTORY_THIN_PIPELINE_AHEAD` | 1 | queue a pipeline at the title's bind | asked_for! |
| `VICTORY_SCREEN_RECTS` | 1 | rectangle-list full-screen draws count as screen passes | asked_for! |
| `VICTORY_LEAVE_OUT` | set to three 16-hex hashes (also play.rs) | pipelines with these shaders are never made | once |
| `VICTORY_WATER_LIGHT` / `VICTORY_WIDE_HEAVY` | unset | run the programs left out on a 32-lane host | once |
| `VICTORY_REFLECT_FIX` | 1 | run the ray-tracing resolve and ray activation without the builder | once |
| `VICTORY_RT_RESOLVE` / `VICTORY_ACTIVATE_RAYS` | unset | per pass: 1 runs it, 0 leaves it out (see `skip_flags`) | once |
| `VICTORY_BVH_BUILDER` / `VICTORY_RT_NATIVE` | `VICTORY_BVH_BUILDER=0` | run the title's structure builder (all-or-none stages) | once |
| `VICTORY_BVH_QUARANTINE` | unset | builder stores stay in host copies | once |
| `VICTORY_SKIP_PIPELINES` | unset | diagnostics only: drop draws with these shader hashes | once |
| `VICTORY_DERIVED_PIPELINES` | 1 (also play.rs) | implement `CreateDerivedGraphicsPipelineStateX`; off: E_NOTIMPL | asked_for! |
| `VICTORY_RECT_GS_WRITTEN` | 1 (also play.rs) | rectangle geometry stage reads only written components | asked_for! |

Pipeline library, cache, book:

| Switch | Cmd default | What it changes | Read |
|---|---|---|---|
| `VICTORY_LIBRARY_LOCK` | unset (off) | 1: one library call at a time | once |
| `VICTORY_LIBRARY_MAP` | unset (on; 0 = read to buffers) | map library files | once |
| `VICTORY_LIBRARY_HANDLE` | unset (on; 0 = close the handle) | keep the mapped file's handle (needed, section 7) | once |
| `VICTORY_LIBRARY_TRIM` | unset (on) | let mapped pages go when memory is short and loads stop | once |
| `VICTORY_LIBRARY_STORE_LATER` | unset (on) | stores do not wait for a save | once |
| `VICTORY_LIBRARY_SAVE_S` | unset (20) | seconds between saves | once |
| `VICTORY_LIBRARY_STATIC_SAMPLERS` | unset (off) | 1: keep static-sampler pipelines in the library (wrong sampling seen) | once |
| `VICTORY_PIPELINE_SAMPLER_TABLE` | 1 | samplers as a table in the sampler heap tail, not static | once |
| `VICTORY_SAMPLER_TAIL` | 1024 (default in code 256) | tail slots in every sampler heap | once |
| `VICTORY_SAMPLER_SUBRUN` | 1 | share blocks by sub-run | once |
| `VICTORY_ROOT_SRV_DIRECT` | unset | 1: root SRVs/UAVs as root descriptors (unbounded) | once |
| `VICTORY_ROOT_DATA_STATIC` | unset (0) | bits: root CBV, SRV of non-storing stages, SRV of storing stages declared static-while-set | once, changes root signatures (new library) |
| `VICTORY_PIPELINE_BOOK` | 1 (also play.rs) | write the book of every title pipeline (feeds `victory warm`) | once |
| `VICTORY_PRELOAD_AUTO` / `VICTORY_PRELOAD` / `VICTORY_PRELOAD_ONLY` | auto on unless 0 | launcher runs `preload --if-needed` before the title; `VICTORY_PRELOAD=1` forces; `PRELOAD_ONLY=1` only preloads | launcher |
| `VICTORY_SHADER_SAVE` | unset | write each container and its DXIL to a folder, named by hash | once per shader |
| `VICTORY_PIPELINE_DUMP` | unset | write description of unknown creation methods / pieces to a folder | once |

Pieces (device methods 0x218 and 0x1c8):

| Switch | Cmd default | What it changes | Read |
|---|---|---|---|
| `VICTORY_PIPELINE_PIECES` | 1 (not in play.rs) | make pipelines from pieces; unset: the title's creation call fails as before | once |
| `VICTORY_PIPELINE_PIECES_ONLY` | graphics | only that kind (compute or graphics; all = both) | once |
| `VICTORY_PIPELINE_PIECES_REFUSE_UNTRANSLATED` | 1 | translate at creation on the title's thread; refuse a stage that failed now or in an earlier run | once |
| `VICTORY_PIECES_COMPUTE_ONLY` / `_EXCEPT` | unset | pick compute programs by hash prefix | once |
| `VICTORY_PIECES_COMPUTE_FIX` / `VICTORY_PIECES_GRAPHICS_FIX` | unset / 1 | heap pointers get layout entries (in container bytes) | asked_for! |
| `VICTORY_PIECES_MESH` | 1 | make mesh pipelines from pieces using the book's stock containers | asked_for! |
| `VICTORY_PIECES_IDENTITY` | unset | pieces program takes its stock part in the indirect-light stand-in | asked_for! |
| `VICTORY_PIECES_PUBLIC` / `_ELEMENT_WORDS` / `_DEPTH_BIAS` / `_DUALSRC` / `_PHSO` | unset | register and element-word readings (some on by default, 0 turns off) | once, in victory-shader |
| `VICTORY_PIECES_FP16_HALF` / `VICTORY_PIECES_HEAP_PAIR` | 1 / 1 | 16-bit half input row; heap pointer pair retry | once |

Translation (victory-shader; all baked into the cache key; none live):

| Switch | Cmd default | What it changes |
|---|---|---|
| `VICTORY_EARLY_DEPTH` | unset in cmd (set 1 in play.rs) | pixel programs that test depth first get the host's early depth test |
| `VICTORY_SHADER_OPT` | unset | bit set of clean-up passes over the code |
| `VICTORY_SHADER_HOT` | unset | cuts to barriers and handle loads: 1 all; bits 2 fuse, 4 trail, 8 hoist, 16 runs, 32 guards, 64 votes |
| `VICTORY_FIRSTLANE_FUSE` | unset | one round of barriers for a first-lane read |
| `VICTORY_WAVE_WIDE` / `_WIDE_LAST` / `_DEEP_SKIPS` / `_LOCAL` / `_OWN_BITS` / `_RECOVER` / `_BARRIER_CUT` | unset except RECOVER=1, WIDE_LAST=0 | form choice, section 5 |
| `VICTORY_SCC_WAVE` / `VICTORY_LANE_SPLIT` / `VICTORY_PAIRED_LANES` | 1 / unset / 0 | wave-wide SCC branches with per-lane retry; split refusal; paired form |
| `VICTORY_SHADER_PATCH` | unset | code rules of the title's facts applied before decoding; runs the defragmentation | once |
| `VICTORY_WATERFALL_FORMS` | 1 | a proven waterfall loop stays proven in the program's other forms |
| `VICTORY_GROUP_SYNC` | unset | which group barriers wait |
| `VICTORY_SHADER_PACK16`, `_ADDR2`, `_RAW_GRAPHICS`, `_BFM64`, `_MASK_SELECT`, `_PS_MIXED_INTERP`, `_FETCH_FORMATS` | 1 each | translation gaps closed; some only retry a refused program |
| `VICTORY_COMPUTE_IMPLICIT_LOD`, `VICTORY_HELPER_OWN`, `VICTORY_FIRSTLANE_OWN`, `VICTORY_FILTER_3D`, `VICTORY_F16_NEAREST`, `VICTORY_MED3_CLAMP`, `VICTORY_MINMAX_NONZERO`, `VICTORY_STRICT_JOINS`, `VICTORY_THREAD_TICKET`, `VICTORY_MESH_FIRSTLANE`, `VICTORY_MESH_OUTPUT_STRICT`, `VICTORY_SHADER_LDS_SUB_CAS` | unset | semantic fixes and experiments, each documented where read in victory-shader |
| `VICTORY_RDNA_FLOAT` | unset | exact RDNA float rules (host_settings) |
| `VICTORY_PORT_CBV`, `VICTORY_NATIVE_DRAW`, `VICTORY_BVH_FAST_MEM`, `VICTORY_BVH_FENCES`, `VICTORY_BVH_BOUNDS` | unset (FAST_MEM=1 only with the builder) | constants as raw bytes, index tables, builder memory forms |
| `VICTORY_SHADER_LOOP_LIMIT` | unset | diagnostics only: lower the translated loop limit (2^20 default) |
| `VICTORY_LOOP_LANE_EXIT` | unset | `1`: a compute loop closed by an unconditional jump leaves, through the hang guard's exit, when no lane of the host wave has its EXEC bit at the back edge (c4183d3c spun 4,096 passes: 0.46 ms); `2` without the proof about the loop's ways out; replay only so far (findings 3/12) |
| `VICTORY_COUNTED_LOOPS` | unset (on), `0` disables | a scalar loop proven to terminate at a literal bound within 4,096 passes (`emit/counted.rs`) keeps its own exit instead of the 128-pass pixel guard; three BRDF/LUT integrators are known to take 256/512 passes. Dynamic or excessive loops retain the guard. Shader cache changes; unit-tested only, not run in the game after this default change |
| `VICTORY_SELF_MUL` | unset | `1`: no zero guard on a legacy multiply of a source by itself (exact for every input); counter `translator.self_muls`; replay of two captures: same picture, -0.11 ms, under the noise |
| `VICTORY_HOST_WAVE`, `VICTORY_VIEW_LIMIT`, `VICTORY_INDEX_TABLES` | unset | for `victory translate`: translate as for another host |
| `VICTORY_DXIL`, `VICTORY_PC_DXC` | unset | path to `dxil.dll` for the validator; dxc for tests |

Diagnostics (not translation): `VICTORY_WAVE_WHY`, `VICTORY_DESC_WHY`, `VICTORY_PAIRED_DEBUG`, `VICTORY_SHADER_CENSUS`,
`VICTORY_D3D12_DEBUG` (debug layer), `VICTORY_D3D12_BACKGROUND=0` (host's background shader work off), `VICTORY_MESH_TEST`
(keep only mesh draws whose shader hash ends in given digits).

## 7. Invariants and races

What must hold:

1. **Never compile on the title's recording or loading thread.** The title's watchdog ends a 30 s frame (AGENTS.md).
   A first world frame wants over 1,200 new pipelines; made inline it took more than 30 s (`make.rs` header,
   decision 0007 "Pipelines made off the title's threads"; those decision files are not in docs/ of this tree).
   Known places where a title-side thread still makes or translates:
   `make::now` (called by `builder_runs`: waits for a worker that has the pipeline, else makes it on the caller),
   `make::made_here` (`VICTORY_PIPELINE_WAIT_SELF`, only known-cheap library loads) and
   `pieces.rs::refuse_failed` (translation, not compile, at creation, with REFUSE_UNTRANSLATED on).
2. **A refused or failed pipeline is final.** `made` holds `None`; every draw of it is dropped for good. For pieces, the
   refusal happens at creation, so the title never gets the object; for streams the title keeps an object that can
   never draw. `failures.rs` counts the reasons.
3. **All or none for the structure builder.** Its compute stages (those with a spilled user-data table,
   `of_builder`) feed each other through memory. A stage that runs on what a dropped stage never wrote stores through
   garbage offsets into neighbouring title objects (run 98: 14 of 35 stages translated, the title died within a
   second). `builder_runs` allows a dispatch only when every builder pipeline has a host pipeline; `builder_rests`
   stops them for the frame and the next when one cannot be bound. Only with `VICTORY_BVH_BUILDER=1` (Cmd sets 0).
4. **Translation settings are part of the cache key.** Any switch that changes the DXIL must be in `shader_cache::build`
   (or in the container bytes). The host wave size and view limit are in the key through `host_settings`; `translate`
   opens the host first (`probe_view_limit`) so they are known. If the host cannot be opened, the wave size stays 0 and
   translations are made and cached for that (inferred from `HOST_MAX_WAVE` default 0).
5. **Static samplers never go through the library.** The driver puts the places of static samplers into the compiled
   pipeline; loaded in another process they point at other samplers (measured: a linear sampler read a 3D table
   unfiltered, posterized light, 2026-11-26). Hence the sampler tables. Stages that cannot have a table (tail full,
   integer border colour) are compiled every run; the frame line counts them (`sampler_tables` in "host pipeline
   library saved").
6. **The library file's handle stays open while mapped.** If the file is replaced and the handle was closed, pages not in
   memory read as zeros; the host's library reads them as stored pipelines and the driver, handed zeros, removes the device
   (DXGI_ERROR_DRIVER_INTERNAL_ERROR, runs 72, 73, 82). `removal_note` reports how many pages read as zeros.
7. **The library is written in segments, never the whole file.** One 3.4 GB file saved whole every 20 s made 1.3 to 8.7 s
   frames (mf3-1130-1618). A segment closes at 128 MB and is not written again.
8. **Root signature and DXIL decide the library name.** Changing `HostPipeline::new`'s root parameter order or flags, or
   a switch that changes `ROOT_DATA_STATIC`, needs one warm-up run (the library then misses and compiles).
9. **The translation's DXIL may be gone from memory.** `Shader::dxil` re-reads it from the cache after 30 s idle; it
   warns "E-GPU-PIPELINE-SHADER-CODE-GONE" if that fails. `sweep_code` does nothing without a cache.
10. **Left-out pipelines are not "being made".** They have no queue state (counted separately) and a run that counts them as
    waiting hides real backlog (`make::state` returns "left out").
11. Pieces: a description is read to the stack, parsed, dropped; code and metadata are read once, straight into the container.
    A call must read, hash and return (some 8,000 arrive within milliseconds); decoding the code belongs to workers.

Known faults and history (grep these names in docs/findings.md, docs/tried.md, docs/bug-journal.md):

- "A cold start's pipelines, in the order the picture needs them (RTX 4070 SUPER, 2026-11-27)": a cold library gave 3.5 fps and a
  dark picture for 100 s. Fixes: slow lane reserve, compute first, boost.
- "The early list in the order the picture first drew with it (2026-11-27)": first-use order halves drops, does not shorten the
  cold start (bounded by 13 to 15 pipelines a second).
- "Frame generation on, no pipeline made outside the library" (2026-11-27): tail 1024 left no static stages.
- "Pipeline pieces: refusals taken by default (2026-11-28)" and "Pipeline pieces: 16-bit half and the extra stage (2026-11-28)":
  mesh pieces refused 11,000 times until `VICTORY_PIECES_MESH`; dual-source blending decoded but never run in the game.
- "Compute pieces against the console's serializer (2026-11-28)".
- "The preload, 30/11" (3 sources of slowness in step 1, the driver's one-writer cache in step 2).
- "Paired isolation and loop regression" and "Follow-up on 30/11": the paired form lost hair and canopy; fixes for READLANE,
  divergent loops; `VICTORY_PAIRED_LANES=0` stays. tried.md: "PAIRED_LANES=1: foliage and hair vanish".
- "Mesh READFIRSTLANE: a reproduced wave-width mismatch" (`VICTORY_MESH_FIRSTLANE`, off; not proven to cure the live flicker).
- findings, "FPS at dusk, 29/11", list "What is wrong to do": `VICTORY_WAVE_WIDE_LAST=1` costs 51 ms against 26.
- bug-journal, 2026-11-27 (Pacific): "Indoor light that takes forever" (the cold start above); 2026-11-27 (Brasilia): the first `VICTORY_BVH_FAST_MEM=1` run. Run 98 (builder all-or-none) is told in the `pipeline.rs` comment on `Builder`.
- Races fixed in code comments: worker ending without unwinding (rescue); panicking build (caught); two threads making one
  pipeline (`building`); store waiting for a save (`LATER`); library lock (87 to 96 of 110 looks waiting, run 49);
  pipeline workers waiting for a save lock while a screen pass waited 2.5 s (`mf3`, findings "Freezes of 1 to 9 s").
- Open: translation of wave64 programs the card makes slow (`WIDE_KERNELS` run; the seven wave-wide heavy ones are left out);
  the 25 ms bisect of the wave-wide forms is "still open" (findings, "FPS at dusk, 29/11"). The text there calls the built-in list `WIDE_PER_INSTANCE`; in code it is `WIDE_KERNELS`.

## 8. How to look at it

Log lines (grep these exact words; release builds print only frame lines, diagnostics builds print more; `VICTORY_LOG=info`
or the diagnostics launcher `Play-VIctory.cmd diag`):

- `pipeline workers` (workers, slow limit) and `extra pipeline workers while the picture waits`.
- `host pipeline wait budget per frame`.
- `shader translated` (per shader: stage, hash, user_data, samplers) and `shader does not translate; its pipelines' draws are dropped`
  (id E-GPU-PIPELINE-SHADER-DOES-TRANSLATE-PIPELINES). Summaries: `shaders that do not translate, by reason` and
  `shaders that do not translate at the first world frame`.
- `shaders from the cache and translated so far` (hits, misses; after frame 256).
- `first bind` (pipeline, frame, stage, hash).
- `host pipeline`, `host mesh pipeline` (made), `no host pipeline: ... (logged once)` (refusal by reason),
  `host pipeline refused`, `host mesh pipeline refused`, `host pipeline refused with the rectangle geometry stage`.
- `host pipeline library` (files, bytes at start), `host pipeline library saved` (bytes, early, made, loaded, started_early, loads, misses,
  bypass as count/sum ms/longest ms, sampler_tables), `host pipelines all made` (made, loaded, started_early),
  `host pipelines stored after a save`, `title pipelines known from earlier runs`, `title pipelines written down`.
- Frame line: `dropped N without a host pipeline (M being made) and K indirect (L of all these left out on purpose ...)`.
  Warm condition: zero dropped for pipelines and zero in the queue (docs/measuring.md).
- Diagnostics builds: `host pipeline queue: S screen, C compute, R requested, E early, L slow (N of them being made); B workers busy`;
  `dropped X/frame without a host pipeline: <why>` per reason (id E-GPU-HOST-DROPPED-FRAME-WITHOUT-HOST).
- With `VICTORY_PIPELINE_WAIT_ONCE=1`: `waits for host pipelines by draws and dispatches in the last N s` every 5 s.
- Long waits: `a pass over the screen was waited for`, `a dispatch waited for its compute pipeline`,
  `a dispatch waited for its compute pipeline and it is still not made` (E-GPU-PIPELINE-MAKE-COMPUTE-WAIT-ENDED); freeze phase
  names "waiting for a host pipeline (the frame's budget)" and "waiting for a host compute pipeline" show in STANDING lines.
- Pieces: `pipelines from pieces: calls refused by reason` (every 30 s and on a new reason), `a pipeline is not made from its pieces`
  (E-PIPE-PIECES-NOT-MADE), `pipelines of this creation method are left to the title on purpose`.
- Builder: `the ray-tracing structure builder runs` / `stays off` / `rests`.
- Pixel and compute translation counters: `pixel programs translated so far whose console code tests depth before them`.
- Worker failures: `E-GPU-PIPELINE-MAKE-WORKER-ENDED`, `E-GPU-PIPELINE-MAKE-BUILD-PANICKED`, `E-GPU-PIPELINE-MAKE-PIPELINE-WORKER`.

Probes and tools:

- `victory translate <paths> [--validate] [--pipelines] [--list]`: translate every container offline, validate with `dxil.dll`,
  make a host pipeline for each, one line per program and outcome (set `VICTORY_HOST_WAVE=32` and `VICTORY_VIEW_LIMIT` to
  what the run's log says of the host). `--warm <file>` translates only the hashes in a file.
- `victory shaders`, `victory warm [--used] [--again] [--list-no-host]`, `victory preload [--if-needed]`, F1 "PRELOAD SHADERS".
  `warm --used` makes the early list's pipelines in first-use order.
- `victory shader-info <files> [--verbose|--disasm]` and `VICTORY_SHADER_SAVE=<dir>` to look at a container and its DXIL by hash.
- `VICTORY_WAVE_WHY=1` (the forms tried and why they stopped; `WAVE64-LDS` lines), `VICTORY_DESC_WHY=1`.
- `VICTORY_SKIP_PIPELINES=<hash,..>` (diagnostics) and `victory replay --skip-shader <text>` to leave a program out and see
  the picture change (docs/replay.md). Use replay first for a change only the card sees.
- `VICTORY_AB`: only for the live (`toggled!`, `asked_for!`) pipeline-side switches; not for translation switches.
- `VICTORY_PIPELINE_DUMP=<dir>`: descriptions of creation methods that are not understood (outside the repo).

Tests that cover this area (all existing; run only the ones the change touches):

- victory-gpu unit tests in `pipeline.rs` (`pipelines_keep_their_shaders`, `streams_yield_their_shaders`, program-name and
  skip-hash parsing), `pipeline/make.rs` (`worker_count_follows_the_processors_and_the_switch`, panicking builds, waits ending,
  priority order tests, `skip_wait` tests, `reflect_fix_keeps_both_passes`), `pipeline/library.rs` (names, early list, replaced
  mapped file still reads, concurrent atomic writes), `pipeline/host.rs` (sampler blocks and tail, blend, depth bounds,
  mesh pipeline loads from the library; some need dxc and a host device), `pipeline/pieces.rs`, `pipeline/known.rs`.
- victory-shader: `emit/*_tests.rs` (`wave64_tests`, `wave_local_tests`, `waterfall_tests`, `paired_tests`, `valu_tests`,
  `mesh_firstlane_tests`, `diff_tests`, `size_tests`, ...): Windows only, run on a card and `dxil.dll`. Several use constructed
  programs, not the title's.
- Gates in AGENTS.md (clippy, workspace tests, `cargo xtask policy`) cover compilation only for this part's runtime behaviour.
  A change in `crates/victory-shader/src` retranslates everything (about 36 s of preload) and the next run is cold; gather
  such changes in one commit.

## 9. Costs

Measured (run or document named; one run each unless said):

- Translating all shaders: 25,985 containers in 36 s on all cores (30/11, "The preload, 30/11"; processor time 603 -> 308 s,
  wall 147 -> 36 s; with everything in the cache 24 s -> 1.3 s). Biggest compute structurisation about 0.4 s each
  (`make.rs` header, not tied to a run).
- Making host pipelines, cold (no library, no driver cache): 12 to 14 a second with 8 workers (runs pso-cold, -fix, -fix2,
  2026-11-27); 18 a second while the title still showed menus; the slow list: 1,731 of 3,068 early pipelines, median 3.2 s, longest
  56 s. `victory warm --used` on a cold cache: 332 s for 3,085 pipelines (median 279 ms, p99 9.3 s), so the launcher does not run it.
  Driver compile "some 3.4 s" (`make.rs` header).
- Library: a warm start loads 11 pipelines a second (run warm1; 1,041 at 24 s, 2,389 at 150 s) with the early list FIFO;
  2,135 loads took 138 s against 325 made 815 s (`host.rs` sampler comment, run 2026-11-27 tail 256). Library pages in memory:
  1,352 MB before mapping (run 60), 1,490 MB read in a minute (run 65). Host DXIL in memory 611 MB before the 30 s sweep
  (17,561 translations, run ntm2).
- Waits and drops: cold start, draws dropped for a pipeline being made, sum over the log lines: 5,542 (peak 1,318) before,
  2,237 with compute-first and boost, 555 (peak 207) with the slow reserve. Warm: 0.8 a frame (run mirrorab2); 249 to 338 a
  frame in the world's first frames of run warm1. Before the shared budget, five recording threads waited the whole half
  second each: 2,504 ms of waiting in every such frame (runs 34-49). Waits of up to about 215 ms a frame (list threads 780 to
  260 ms) while unmade pipelines stood in the line (run of 2026-11-26; the reason for `WAIT_ONCE`). `WAIT_ONCE`,
  `WAIT_BACKLOG` and `SLOW_WORKERS` in Cmd come from the Kemerd loading set (frames over 250 ms in the first 120 s 32 -> 11;
  runs s-base, s-fast, s-mine; "not isolated one by one").
- Library saving: one 3.4 GB file written whole every 20 s: 6.7 GB by two saves, frames 1.3 to 8.7 s (mf3-1130-1618). Now
  128 MB segments at 60 MB/s; mf5: 0 frames over 50 ms in the last 62 s.
- Card cost of translated programs: the water's tiled light about 15 ms of the card (25 fps with against 30 without, runs
  r_water1, r_water3, 2026-11-26); the wave-wide forms together 25 ms (runs d2 to d5); `WAVE_WIDE_LAST=1` 51 ms against 26
  p50; the decal heap defragmentation 5.7 ms (runs gpu1, gpu2). `VICTORY_RDNA_FLOAT` is listed under "not worth it"
  (0.8 ms) in findings; scalar buffer loads four dwords a call (`SHADER_OPT=127`) no gain.
- `VICTORY_SHADER_HOT`: static barrier count 5,361 -> 3,414 over 2,849 programs; milliseconds on the card not measured.
- Per-frame CPU of the pipeline layer on a warm run (`ready`, `bind`): not measured on its own here; see 02 and 05 for the
  list threads' cost. Waiting for pipelines appears in the frame line only as the drop count and, in diagnostics builds,
  in `copystat` PipelineWaitUs.
