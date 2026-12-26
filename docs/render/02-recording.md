# 02 - Recording: list calls, written-down lists, draws and dispatches

Part of the map of how one frame of the title is drawn by this layer. Read
the other parts by name: 01-frame-and-threads.md, 03-descriptors-and-constants.md,
04-memory-copies.md, 05-submission.md, 06-landing.md, 07-textures.md,
08-pipelines-and-shaders.md, 09-present-indirect-rt.md, 10-tools-and-debugging.md.

State of the code described: branch claude/fps30-integ on 2026-12-01
(commit c5d42b6a and later). Where a statement is not read directly from the code it says "inferred".

## 1. What it is for

The title records its frame into command lists with the console's list
methods. This stage is those methods. It keeps what the title set for its
draws (pipeline, heaps, root arguments, vertex and index buffers, targets),
and at each draw or dispatch it brings a host D3D12 list up to date and
records the host call. It also turns the console's barriers, waits, value
writes and copies into host commands or into work for submission time.

It runs in one of two forms. Without VICTORY_THIN each method does all of
that inside the title's call. With VICTORY_THIN=1 (the launcher's default) the
call only writes its arguments into a stream of words, and threads of ours
run the stream later, in order, through the same code on a list the title
never sees.

## 2. Where it sits

Input: the title's calls through the list's method table, from the title's
recording threads (its job threads; thin.rs says five). They come after
the title has made a list (device create calls) and before its submission.

Output: host lists (HostList, one D3D12 list each) holding the recorded
commands plus deferred steps (Deferred), taken from the title list at its
submission and run by the queue code (05-submission.md). Descriptor and
buffer data needed by those commands is made by other parts: tables in
03-descriptors-and-constants.md, buffer copies in 04-memory-copies.md,
textures in 07-textures.md, pipelines in 08-pipelines-and-shaders.md, indirect
executions and present in 09-present-indirect-rt.md.

Entry points:

- `list.rs::create_allocator`, `list.rs::create_list`, `list.rs::create_list_x` make the
  title's objects (`list.rs::new_list`, `list.rs::boxed`). The allocator is an empty
  object: `list.rs::allocator_reset` does nothing.
- The method table: `list.rs::METHODS`, `list.rs::MORE_METHODS`, `list.rs::NEWER_METHODS`,
  built by `list.rs::list_table` (older layout: LIST_FUNCTIONS; newer titles' layout
  shifts every slot from 59 on by two: `list.rs::newer_slot`).
- The thin table: `list/thin.rs::table` (the same table with 50 slots replaced, see MINE).
- Draw state methods: the `state` module in list.rs, which calls
  `draw/calls.rs::State::draw`, `State::draw_indexed`, `draw/dispatch.rs::State::dispatch`, `State::dispatch_mesh`, `draw/indirect.rs::State::execute_indirect`.
  `host/rec.rs::mesh_list` caches the List6 interface of the same host list;
  every access still begins recording and flushes held barriers.
- Barriers: `list.rs::barrier`, `list.rs::barrier_groups` (enhanced groups, read by
  `list/enhanced.rs`).
- Hand-off to submission: `list.rs::detach`, `list.rs::detach_parts` (plain) or
  `list/thin.rs::submitted` (thin; the line in `queue/behind.rs::submit` then unfolds the
  recordings into our lists and calls the same `jobs_of`). Back from the queue:
  `list.rs::recycle`, `list.rs::tables_done`.

## 3. Threads

- Title recording threads: run the table methods. Non-thin: they run the whole
  of State::draw etc. Thin: they only append words (Front::put, put_with) and
  hand a chunk over every 1024 words (CHUNK). They also read what must be read
  at the call (section 4).
- victory-list-0..N (thin.rs::start, VICTORY_THIN_THREADS, default 8, clamp 1
  to 32; the launcher sets 6): pop a Recording from the READY queue, run
  Recording::run. One recording is run by one thread at a time (the scheduled
  flag in Inner), so its calls stay in order. They are registered as "keep many
  on fast cores" threads, take no part in draining the submission line
  (queue::no_drain_here) and with VICTORY_LIST_HIGH=1 run at the highest
  priority of their class.
  `VICTORY_THIN_SUBMITTED_FIRST=1` (player trial default on, raw run off) admits
  verified-submission work by its first submit age before speculative work,
  with a bounded speculative quota. A translator may yield at a chunk
  boundary without relinquishing its recording's scheduled token.
  `VICTORY_THIN_PARK_CLOSE=1` (player trial default on, raw run off) parks only a
  terminal close whose heap pass is already running on the aside thread;
  the same token and entire stream stay owned by the continuation. The aside
  publication wakes it exactly once and the original CLOSE consumes the
  result before the recording can be submitted or replayed. Queued/local
  claims, late-coming work and special capture paths retain the old wait.
- victory-lists-ahead (list.rs::top_up): makes idle host lists ahead of need
  (target SPARE_HIGH 32 below SPARE_LOW 16 left; compute lists half of that, only
  after one was asked for). Woken through a one-slot channel.
- The submitting thread (victory-submit, queue/behind.rs): waits for the
  recordings of a submission to be translated (Job::settle calls Recording::wait),
  then detaches the lists. A finished recording wakes it: `queue::line_moved`,
  or with VICTORY_WAKE_LAST_LIST only when the last list of a submission is done.
- The thread that gives lists back after their flight calls list.rs::recycle
  (inferred: the landing/flight code of 05-submission.md; the caller sites are
  host/settle.rs, host/late_helper.rs and queue.rs).

Locks, in the order they are met:

- Per title list: `List.state` (crate::light::Light, a std mutex unless
  VICTORY_LIGHT_LOCKS=1 makes it a spin lock) is taken once per state call
  (with_state, with_binding). `List.uploads` (Mutex).
- Thin: Recording.inner (Mutex), READY (Mutex) with the WORK Condvar, WORDS,
  BACKS (Mutexes). `IDLE` counts waiting list threads under READY's lock.
- Global pools: IDLE and IDLE_COMPUTE (host lists), VALUE_WAITS (waits recorded
  and not yet submitted), host/allocators.rs DIRECT and COMPUTE pools,
  host/lists.rs PRELUDES and PRELUDES_COMPUTE. Each is taken for a push or pop only.
- HostList internals: deferred (Light), states, twins, scratch, prelude, held
  barriers in Rec (Mutex). The D3D12 list inside is recorded by one thread at a
  time; the Pooled list may change thread between recordings.

Who waits for whom: the submitting thread waits for list threads (translation);
list threads wait for pipelines the first draw needs (thin.rs
pipeline_ahead doc: the first draw a translating thread reaches asks and waits
within the frame's budget, 08); title threads never wait
for list threads, except through the line's room limit (queue/behind.rs::room,
inferred from its name: a submission waits for room in the line).

## 4. Data and where the bytes are

### 4.1 Objects

- `List` (list.rs): the object the title holds. `#[repr(C)]`, with the console
  layout first (object, kind, put pointer + 4 limits all zero so every inline
  packet check in the title fails and each command becomes a method call;
  root header arrays and the pipeline shadow the title's inlined code reads;
  a 256-word area for newer titles), then ours: uploads, host (Option<HostList>),
  state (Light<draw::State>), earlier (Vec<Part>), gate (Vec<ValueWait>), open,
  front, thin (Front), direct. Two const asserts pin put at 0x18 and the end of
  pipeline_shadow at 0x560.
- `Part`: a host list closed at a wait for a memory value, with the waits the queue
  stands at before it runs.
- `Detached`: what a submission takes from a title list: the HostList, the Upload
  blocks (allocate_upload memory) and the whole draw::State (it owns the dynamic
  descriptor slots), plus a Taken counter. Given back by recycle.
- `HostList` (host/lists.rs): engine (Direct or Compute), list (rec::Rec), deferred
  (Deferred), scratch, states (host texture states the list assumes, which also
  keeps those textures alive), twins, prelude and handoff (lists that make
  transitions before it), epoch, title_calls, left_open marks, indirect_run
  and the held indirect execution, indirect scratch and batch buffers.
- `Deferred`: work for submission time, in recorded order: `copies: Steps`
  (Step::Copy, Fill, Refresh, RefreshSet, Run, Host, GpuWrite, Texture, Plane,
  Placed), upload buffers the commands read, kept host objects (pipelines,
  root signatures, heaps), bottom-of-pipe writes (writes), read-backs (backs),
  the summary built at close (VICTORY_LIST_SUMMARY). Reset with the host list.
- `rec::Rec`: the D3D12 list behind a Deref. Every use through Deref begins the
  pooled list and flushes held barriers first. Flags: any, quiet (the last thing
  recorded but barriers was a wait for every shader write), clamped.
- `allocators::Pooled`: the D3D12 list plus a shared allocator taken at the first
  command and given back at close. Up to VICTORY_LISTS_PER_ALLOCATOR (16)
  recordings lie one after another in an allocator; it is Reset only when no one
  else holds it (Arc strong count 1).
  Unless `VICTORY_ALLOCATOR_IDLE_TRIM=0`, the periodic sweep also retires
  exclusively pooled allocators idle for at least 30 seconds without host
  pressure: keep 32 idle allocators per engine normally, 8 under pressure.
  A new recording takes the newest full allocator whose recordings have run
  (`VICTORY_ALLOCATOR_NEWEST_FIRST=0`: the oldest), so the older ones go cold
  and the trim can find them.
- `draw::State`: per title list, what the title set and what the host list has.
  Title side: pipeline, heaps [view, sampler], graphics/compute: Vec<Root>,
  vertex [32], index, targets, depth, topology, viewports, scissors, blend,
  stencil, depth_bounds, window and batch (indirect clamps). Host side:
  host_pipeline, host_roots [graphics, compute], host_heaps, host_targets,
  dedupe (root dedupe cache), sampler_tail, fresh_tables, rests, dynamic (the
  dynamic descriptor slots held: heap, host heap id, first, count), root_srv_slots,
  root_uav_slots, holds, native, rebinds [constants, others].
- `Root`: None, Table(handle), Constants(Vec<u32>) or View(address).
  `VertexView` and `IndexView` are #[repr(C)] and match the title's structures.
- thin.rs: `Front` (on the title list: recording, words, closed, submitted, builder,
  root_c, uav_small, size_queries, direct), `Recording` (shared with the line:
  inner{chunks, kept, scheduled, back, closed, groups}, done, moved, abandoned),
  the Plain ops (macro plain!) and the extra ops RESET to EXTERNAL.

### 4.2 Where the bytes are, hop by hop

What the title hands us at a call is a pointer to its own memory. For each kind:

| Thing | At the call (non-thin) | At the call (thin) | Later |
|---|---|---|---|
| Scalars (topology, stencil, counts, draw arguments) | used or stored in State | stored in the stream (words) | replayed by a list thread |
| Viewports, scissors, blend factor, heaps array, constants arrays, index/vertex view structs, barriers array, copy locations, clear rects and colour | read, stored in State or applied to the host list | copied into the stream (put_with) | replayed from the copy |
| Render target and depth views | the descriptor record is read (descriptor::rtv_record) | the record (RtvRecord) is copied into the stream because its slot may be written again at once | host views made from the copy |
| Descriptor table, root view | only the handle or GPU address is stored (Root::Table, Root::View) | the same word in the stream | the table's descriptors are read from the title's heap at the draw (State::tables, 03), on the list thread |
| Vertex and index data, root constant buffers, indirect arguments | not read | not read | refreshed from title memory into the host copy at submission (Step::Refresh, Step::Fill; 04) and read by shaders on the card |
| Enhanced barrier groups | read at the call (groups_wait, groups_past, or groups_words) | read at the call and kept as a flag word or the words of a plan | recorded from the words |
| allocate_upload block | Upload made and pushed on List.uploads | Upload made at once (the title writes into it), pushed on the back list when its UPLOAD word is reached | kept until the list has run (Detached._uploads) |
| Pipelines, resources, heaps (objects named) | pointers stored | pointers stored | must live until the list has run |
| Bottom-of-pipe value writes | deferred (HostList::defer_write) | same, from the list thread | stored in title memory once the list has run |

Hops of bytes made by this stage itself:

1. Title memory (the constants, vertices, indices the title wrote) -> our PC
   copy (the host copy of the buffer, crate::shadow) -> card. The recording
   does not move them: State::prepare_inner calls shadow.refresh(list, addr, size),
   which adds a Step::Refresh to the list (executed at submission, 04) and takes
   shadow.gpu(addr) for the host view. One move at submission, not at the call.
2. Root constants: the title's dwords -> a Vec<u32> in State (small PC copy)
   -> user-data words and root 32-bit constants recorded into the list
   (SetGraphicsRoot32BitConstants). The list's own memory is the D3D12
   allocator; it goes to the card at execute.
3. Descriptors: the title's heap (title memory) -> dynamic slots of the host
   view heap (03). With VICTORY_NATIVE_DRAW=1 a table is a run of heap indices
   in one buffer in the card's memory (mapped), written by the CPU and never
   read by it (draw/native.rs).
4. Buffer copies the title records (copy_buffer_region, copy_resource between
   buffers, copy_memory): both sides are title memory with host copies; the copy
   is placed on the card at its place in the list when possible
   (HostList::place_copy, host/place.rs) or deferred as a Step::Copy done
   on the CPU at submission (HostList::defer_copy). Details in 04.
5. Texture copies and clears name host textures directly; states are made by
   ensure_state/transition (section 5).

### 4.3 Why reading later is allowed

thin.rs states the argument. What the console's GPU looks at when the list runs
(descriptor heaps, constants, upload memory, indirect arguments) must stay as it
is until the list has run, because the console GPU reads it then; and no fence
behind the list is signalled before. So reading it later than the call, but
before the list has run, sees what the console would. What D3D12 reads at the
call (array arguments, structures, render target and depth views whose slots
may be rewritten) is copied at the call. Objects named must live until the
list has run. A recording the title resets or releases without submitting is
not run any further (Recording.abandoned).

The same argument applies to the non-thin form for memory: refreshes run at
submission, not at the call. The only difference thin adds is that descriptor
heap contents are read by a list thread while the title thread goes on. That is
the part a title violating the rule showed, and does: the title writes descriptor
records again between the translation of a list and its submission (79 lists a
second, lk2-1201-1508). The rule holds for what the card reads when the list
runs, not for what a list thread reads early. So a recording is looked at again
once the title has submitted it (VICTORY_THIN_VERIFY, section 5.2 steps 6a to 6c).

## 5. Step by step

### 5.1 One list, plain form (VICTORY_THIN unset or 0)

1. `create_list` -> `new_list` -> `boxed`: List with the table for its layout. With
   VICTORY_LIST_LAZY on (default) no host list is made; List.host is None and
   List.open is true.
2. First command that records -> `host_list` -> `host_list_held` -> `fresh_list`: pops
   an idle HostList (pool of the engine: `engine_of`, compute lists only with
   async compute) or makes one (`Host::new_list_of`). `HostList::title_call`
   counts the call and records any indirect execution held back.
3. State-only calls (heaps, tables, constants, root views, index/vertex buffers,
   set_pipeline) use `with_binding`: they take the list through `host_list_held`, are
   not counted as title calls and record nothing. The State only notes them
   (`State::set_table`, `set_view`, `set_constants`, ...) and counts changes in
   rebinds, which crate::indirect::merge uses to join executions.
4. Calls that go straight to the host list (topology, viewports, scissors,
   blend factor, stencil ref, depth bounds, targets) use `with_state`: State keeps a
   copy (for replay after a cut) and records the host call (`State::set_*`,
   crate::draw::viewports etc.). `State::set_targets` skips the host call when the
   same targets are already set (VICTORY_BIND_CACHE).
5. Barriers: `list.rs::barrier` converts the title's barriers (`host_barrier`): transition
   on a texture -> `HostList::transition` (whole resource, from the state the list
   tracked; the first use of a texture records nothing, its prelude brings it);
   split-barrier begin halves are dropped; aliasing and UAV barriers map to host
   resources; a barrier naming a buffer becomes one UAV barrier on everything
   if `shader_wait_due` (not if the last wait is the last thing recorded:
   `Rec::quiet`). Barriers go to `Rec::barriers`, which holds and joins them with
   VICTORY_JOIN_BARRIERS: held barriers stay held across commands that only set
   state (`Rec` has its own methods of those names, and `Rec::state`), two
   changes of one resource with no work between become one or none
   (`host/rec.rs::join`), and the clamps' and the list's closing barriers go the
   same way. Anything that works, and any use of the list through `Deref`,
   records what is held first. So: a raw `&ID3D12GraphicsCommandList` taken from
   `list.list` must not be worked through after a later `Rec::barriers`.
   `State::synced` ends an open clamp batch
   that a dispatch came after. An execution that reads the title's record where it lies, with the title's own wait
   (`VICTORY_CLAMP_PROVED`), leaves the batch open (`VICTORY_INDIRECT_BATCH_KEEP`,
   [findings](../findings-ours-live-2026-12-24.md)).
6. Enhanced barrier groups (newer titles): `list.rs::barrier_groups`: `groups_wait`
   (enhanced::wait_needed) decides if the card must wait for every earlier
   shader write; if so `record_shader_wait` records one global UAV barrier. With
   VICTORY_BARRIER_PRECISE a plan (`enhanced::plan`) may instead record a buffer
   barrier per title buffer (`barrier_groups_scoped`, `Rec::buffer_barriers`, enhanced
   barrier on lists that support it, else a UAV barrier per resource). Anything
   not understood waits: a missed wait is a race, a spare one a stall.
7. Draw: `state::draw`/`draw_indexed` -> `count_draw` -> `State::draw` ->
   `prepare` -> `prepare_inner`:
   a. host pipeline of the title pipeline (`crate::pipeline::host_pipeline`); none ->
      draw dropped, counted (DROPPED, shown in the fps line).
   b. `State::bind` -> `bind_inner`: early textures picked by index, set heaps (view
      and sampler, falling back to ours), set root signature if the list's is
      another, set pipeline state (`HostList::bind_pipeline` keeps it alive), then
      per stage: make the stage's tables (`State::tables`, or `tables_native` with
      native draw), sampler table, user data dwords (`host_word`, `user_value`) as root
      32-bit constants, root CBV/SRV (`root_view`, ours: the directory of title
      memory, the arena, the strides buffers) and root UAV (`root_uav`). Each root
      call is left out if `root_hit`/`consts_hit` says the host list already has it.
   c. vertex buffers the pipeline's input layout reads: find the host copy
      (`shadow::find_any`), refresh it, build the view from `shadow.gpu`; skipped if
      the same as the host list has (dedupe.input). Index buffer likewise.
   d. ensure_state to render target on each bound target and to a depth state
      (write, read, or read with shader resource) on the depth texture;
      `HostList::twin_use` for depth textures with a colour twin.
8. Record `DrawInstanced`/`DrawIndexedInstanced` (rectangles are expanded first
   by `State::rectangles` unless the pipeline has the rectangle geometry stage;
   indexed rectangles are not drawn). `State::drew` ends a clamp batch if the
   pipeline stores to buffers; DRAWN counts.
9. Dispatch: `State::dispatch`: builder stages run all or none
   (`crate::pipeline::builder_runs`), host pipeline or drop, `march`, `bind(.., true)`, optional
   thread-count dimension (flag 0x20, VICTORY_THREAD_DIMENSIONS, on unless 0), `Dispatch`,
   `buffers_written`, then the ambient pass if the pipeline has a role
   (`State::ambient`, which forgets root signature and pipeline: `forget_roots`).
   `VICTORY_MESH_COMPUTE` (off; [findings](../findings-geo-build-2026-12-23.md)): a mesh draw of a listed program is
   prepared as any other, then its work is dispatched on the compute list of the open run
   (`draw/mesh_compute.rs::State::mesh_compute`), and it is told where the outputs lie (two root UAVs). Where no run is
   open, or anything else was recorded since (`Rec::worked`), the host list is cut there (`Rec::cut`: compute list, then a
   new list given the title's state again by `State::replay` and the same target views) and the draw prepared again. If
   that preparation records work or holds a barrier, the draw keeps its mesh program and the mark stays
   (`State::mesh_drawn`), so the next converted draw cuts after that work. What does not end a run
   ([findings](../findings-runs-whole-2026-12-23.md)): state setting commands, converted draws and other draws whose
   programs write no buffer, textures allowed (`State::mesh_run_holds`, `HostShader::writes_buffers`;
   [findings](../findings-run-ends-2026-12-24.md)). A converted draw whose pipeline writes a buffer ends it after itself.
   Behind a draw that stores into a texture (`HostShader::stores_textures`), a converted program that takes any texture
   (`MeshCompute::takes_textures`) cuts first: which texture was stored into is not known. A barrier or pipeline sync of
   the title's ends the run even where the list records nothing for it (`Rec::title_ordered`): a render target or depth
   written in the run may be read by a number from memory after it. The frame line counts the runs only that ended. A batched argument clamp met in a whole run is recorded in the list before the run, which
   `Rec::cut` leaves open until the run ends (`Rec::run_front`, `indirect.rs::open_batch`), unless its pass would write a
   place the run reads (the clamps' 8 places used again, `HostList::next_batch_unread_by_run`): then it stays and ends
   the run. The replay's frame: 13 runs a title frame. The compute list opens with a wait for unordered writes and, with the host
   list's first run, clears the counters and the empty row; it is closed with another wait at the next cut or at the
   close (`Rec::end_compute`). Submission sends the parts after the first list in the same call (`Rec::head`, then `Rec::rest`: any
   other use of a `Rec` is the part being recorded).
   Mesh dispatch: `dispatch_mesh` (x groups only; y*z != 1 warns once). Indirect mesh
   dispatch (`dispatch_mesh_x` with an indirect address) is dropped, with one warning.
10. ExecuteIndirect: `list.rs::execute_indirect`: only a signature with one argument
    of kind draw, indexed draw, dispatch, mesh dispatch (and the console's single
    pass dispatch, run as a plain dispatch) and arguments in a title buffer is
    run, by `State::execute_indirect` (09). Others are dropped and counted in the
    "indirect" figure of the fps line, logged once per signature.
11. Waits and writes: `wait_value`/`wait_value64` -> `wait_for`: with `queue::cuts()` (default
    on) the list is cut (`cut`): the host list so far is closed into a Part, a new
    host list takes over, the State is replayed on it (`State::replay`) and the
    wait stands before it. The console's 32-bit wait takes its own `mask`
    and `flags` words: `ValueWait::holds_for` applies the mask to the guest
    value before comparing with the unmodified reference. The 64-bit wait
    compares its whole value and takes `flags` only. The same typed calls
    pass through the thin recorder. A wait before any work joins the gate. `write32/write64`
    defer the store until the list has run; VICTORY_CUT_WRITES=1 also cuts after
    such a write (off). `sync` ends clamp batches and records a shader wait.
12. `close`: `HostList::close` -> `close_bookkeeping` (flush held indirect execution, twins to
    depth, textures back, common-state returns of scratch buffers, `summarize`)
    then the D3D12 close (a failure is fatal: `host::fail`). `reset`: clears waits and
    uploads, drops cut parts, resets a host list it still holds, resets State.
13. Submission: `detach`/`detach_parts`: `take_host` takes the host list out (lazy: leaves
    none; non-lazy leaves a fresh one open: `HostList::leave_open`), closes it if it
    was left open, takes uploads and State. A list named twice by a submission
    runs once (`detach` orders it again; `detach_parts` runs it twice only if it has one
    part, in the entry being filled).
14. After the flight: `recycle`: drops State (gives back dynamic slots) and uploads,
    resets the host list and pushes it on the idle pool within a budget
    (`current_idle_budget`). `tables_done` gives slots back earlier for lists without cut
    parts.

### 5.2 One list, written-down form (VICTORY_THIN=1)

1. `thin::on` (once): wanted, a host GPU, the submission line on
   (`queue::line_on`, which thin turns on) and `start` spawned the threads.
   Lists made then are `boxed(.., thin=true)`: `front` true, `open` false, no host list,
   thin table.
2. Reset (`thin::list_reset`) -> `Front::begin`: `leave` (a recording not submitted
   is marked abandoned), new Recording, `put(RESET, [pipeline])`. Close ->
   `Front::close`: puts CLOSE, hands over. Calls after close are dropped by `put`
   without a word (a recording exists from list creation: new_list calls begin).
3. Each method of the thin table appends op | len<<16 and its words. Plain
   methods go through the plain! macro (arguments as u64 words, f32 as bits).
   Methods with arrays use put_with (arrays copied after the words). Targets
   copy at most 8 RtvRecords plus the depth one. `allocate_upload` makes the Upload
   at the call and stores its pointer in an UPLOAD word.
4. Small hand-written watchers run on the title thread: `compute_constant(s)`
   remember the first three compute root constants, `compute_uav` the small
   buffer addresses, `set_pipeline` whether the pipeline is a structure
   builder stage; `note_dispatch` uses them to note size queries
   (`Front.size_queries`) for the submission (BVH sizes; 09). Their shape is a
   heuristic on constants (inferred from the code; see section 7).
5. Every 1024 words `hand_over`: the chunk goes to Inner.chunks, the Recording to
   READY once, and one list thread is woken (always if some thread is idle;
   otherwise only when neither VICTORY_THIN_WAKE_IDLE nor VICTORY_TABLES_FAST is on).
6. A list thread runs `Recording::run`: takes the chunk, gets the back list on first
   chunk (`back_list`: a closed List of ours from BACKS, or a new plain List) and
   calls `translate`, which runs each op: plain ones via `run_plain` into the same
   functions the plain form uses (state::draw, super::set_pipeline,
   super::copy_buffer_region, ...), the others in the match (RESET -> super::reset,
   CLOSE -> super::close, BARRIER -> super::barrier, VIEWPORTS ->
   state::viewports, TARGETS (handles pointing into the copied records),
   CLEAR_RTV, CLEAR_DSV, COPY_TEXTURE, BARRIER_GROUPS, EXTERNAL = our own
   work such as DLSS: `list::external`). If the recording was abandoned only CLOSE,
   RESET and UPLOAD words are honoured. The check is every 64 calls.
6a. With VICTORY_THIN_VERIFY (launcher 1, code default off, read once by
   `thin.rs::verify`): while a chunk is translated (the recording not yet
   verified) each draw or dispatch reports the descriptor record it went by
   (`thin::looked_at(handle, 3 words)`). A per-thread table (`Looked`, 4096
   entries, one stamp a chunk) deduplicates identical observations only;
   different words at the same handle are kept, so an A/B/A rewrite cannot
   pass the submitted-record comparison. They are appended to `Inner.looked`.
   24 bytes an observation are kept, no copy of the heap. Words
   that can be run once only (`run_once`, marked on the front) are not
   translated before the title submits the recording.
   `VICTORY_THIN_LOOKED_MOVE=1` (off) gives the recording's observation
   allocation to its exclusive translator for each chunk and takes it back
   before verification. It removes the temporary-vector append and releases
   the capacity after verification, without changing observation order,
   deduplication scope or the final comparison. The byte counters describe
   eliminated append traffic and capacity turnover, not resident RAM saved.
   `VICTORY_LIST_CENSUS=1` (diagnostics builds only, off, read once) adds a diagnostic at the same
   thin-list meter line. It counts direct and fresh group selections, direct
   entry attempts and memo hits, fresh hashes, filled slots and mirror paths.
   Observations include the exact words before deduplication; distinct
   (handle, words) pairs are counted per chunk up to 4096, with overflow
   reported separately, and retained observations are counted on append.
   Path timings are sums of elapsed time from completed chunks, while
   the active chunk wall union splits at meter boundaries. Neither proves
   that the work lay on a frame's critical path. The census adds overhead.
   `VICTORY_THIN_RING_LOOKS=1` (off; needs `VICTORY_NATIVE_R2=2`, live with
   `VICTORY_AB`) does not store, nor read again at the submission, a record
   that lies in a table of the ring of `victory_core::r2gap`: the title writes
   a table once, whole, before any word names it, and the ring gives its
   bytes out again only after the lists that read them have run. What is
   looked at instead is a lap count a slab (taken before each chunk's first
   read, kept once a recording, compared at the submission): a slab entered
   again has the recording translated anew as a changed record would. Records
   outside the ring (persistent heaps, tables that fell to the title's
   allocator) keep the second look. Stats line: "descriptor observations of
   ring tables".
6b. CLOSE then only sets `closed`; `done` is not set. `Front::leave` of a
   recording never submitted lets the once-only words run through.
   `thin::submitted_recordings` (called from `submitted` for each list)
   sets `Inner.submitted` and puts the recording at the front of READY.
6c. `Recording::run`, first pass after the submission (`verified`): if the
   recording was abandoned, or every record of `looked` still reads the same
   (`record_now`, an unaligned read of the title's slot), nothing changes. If
   one is another, the host list is closed if open, `closed` is cleared, the
   kept streams go back in front of `chunks` and the recording is translated
   anew, from its first word (the first word resets the list of ours). Only when
   it is closed, has no chunks, is submitted and verified is `done` set and
   `finish` runs (it wakes the front-ahead and waiters, gives the streams
   back, takes the group counts off and calls `queue::line_moved`, with the
   recording's lock not held). Cost: 24.3 ms p50 / 35.2 p95 against 22.9 / 33.2
   with the fault (vf3, pt0); `THIN_AFTER` (removed) paid 25.4. Log line:
   "recordings whose descriptors were looked at again per frame
   (VICTORY_THIN_VERIFY): n, translated anew m" (`thin.rs::line`).
7. On CLOSE (without VERIFY, and in it once submitted and verified): done flag,
   chunks given back, `front_ahead::wake`, counts of the
   submission groups taken off, and `queue::line_moved` unless it is not the last
   list (VICTORY_WAKE_LAST_LIST).
8. Submission: `queue/behind.rs::submit` -> `thin::submitted` closes the Front, marks it
   submitted and returns the recordings; the job is queued as Job::Lists. The
   line settles (waits for the recordings) and unfolds them into back lists:
   from here step 13 of the plain form applies to the back list.
9. When the Recording is dropped: chunks are given back; a back list left in
   the middle is closed (STATS[3], "left in the middle"); the back list goes
   to BACKS.

The thin form calls the plain code; all draw logic of section 5.1 runs on a
list thread in that case.

## 6. Switches

Defaults are those of Play-VIctory.cmd (the launcher; `VICTORY_TUDO=1` adds
scripts/tudo.cmd, none of whose switches is in this table). "live" means read
through toggled!/toggled_off!/asked_for!: with the `ab` or diagnostics feature and
named in VICTORY_AB (crate::ab) it can be flipped while the title runs; without
that feature it is read once. toggled! is on unless the variable is "0";
toggled_off! is off unless set and not "0"; asked_for! is on only for "1".
"once" is a plain OnceLock read.

| Switch | Launcher | What it changes | Read |
|---|---|---|---|
| VICTORY_THIN | 1 | the form of section 5.2 (needs host GPU and the line) | once (== "1") |
| VICTORY_THIN_THREADS | 6 | translating threads (code default 8, clamp 1-32) | once at start |
| VICTORY_THIN_VERIFY | 1 (code default off) | a recording's descriptor records are looked at again once submitted; translated anew if one changed; `done` only after that (section 5.2, steps 6a to 6c) | once (`switch::on`) |
| VICTORY_THIN_WAKE_IDLE | not set | the wake of a list thread only if one is idle (also taken by VICTORY_TABLES_FAST) | toggled_off! |
| VICTORY_WAKE_LAST_LIST | not set | wake the submission line only for the last list of a submission | toggled_off! |
| VICTORY_THIN_PIPELINE_AHEAD | 1 | the title's bind of a pipeline queues its host pipeline early (crate::pipeline::ask_ahead) | asked_for! |
| VICTORY_LIST_HIGH | 1 | list threads at highest priority | toggled_off! (list threads re-check it in a loop) |
| VICTORY_LIST_MORE, VICTORY_LIST_FEWER | not set | ab builds only: 4 extra list threads; all but four rest | toggled_off! |
| VICTORY_LIST_POOL | not set (on) | 0: host lists are made new and not kept | once |
| VICTORY_LIST_LAZY | not set (on) | 0: a title list always holds a host list | toggled! |
| VICTORY_FRESH_OPEN | not set (on) | 0: the new host list left to a title list is closed at once | once (host/lists.rs::fresh_open) |
| VICTORY_LAZY_PRELUDE | not set (on) | 0: prelude made with the list | once |
| VICTORY_PRELUDE_POOL | not set (on) | 0: each list keeps its prelude | toggled! |
| VICTORY_LISTS_PER_ALLOCATOR | not set (16) | recordings per command allocator; 1 = one each | once |
| VICTORY_IDLE_LISTS_WIDE | 1 | idle host-list pool of 512 outside critical commit | asked_for! |
| VICTORY_POOL_CRITICAL_KEEP | 1 | at critical commit keep the pressured budget (128 lists, 16 MB) and not 32 lists | asked_for! (read only when critical) |
| VICTORY_JOIN_BARRIERS | 1 | barriers held in Rec and recorded in one call at the next work; changes of one resource joined | toggled_off! |
| VICTORY_BARRIERS | not set | "full": every enhanced group waits for every shader write | once |
| VICTORY_BARRIER_PRECISE | not set | buffer barriers in place of the global one for groups of buffers | toggled_off! |
| VICTORY_GROUP_WAIT_SHAPES | not set | no global wait for a texture group (of one barrier, or of several that are each one of these two; texture barriers are 64 bytes apart, read in the title's group builder) that is render target to render target (0x40/0x8 to 0x40/0x8) or render target to unordered access (0x40/0x8 to 0x1000/0x10); the stats line "waits by shape" counts them | toggled_off! (`enhanced::shape_of`) |
| VICTORY_CLAMP_SKIP | not set | an execution of one record reads the title's arguments where they lie, after a barrier of ours (`indirect/straight.rs`; tried, live +1.85 ms card) | toggled_off! |
| VICTORY_CLAMP_GONE | not set | the same, with the wait taken from the title's own buffer barriers that name indirect reads (made buffer barriers on the host copy); a copy not so named is clamped as before (`indirect/straight.rs`, `list::gone_words`) | toggled_off! |
| VICTORY_CLAMP_PROVED | not set | the notes of CLAMP_GONE made by the title's own rule, per barrier and per write, in the list only (CARRY and RANGE are ignored): a title buffer barrier that has the shading stages before it and the execute-indirect stage and indirect-argument access after it notes its whole buffer (an address range) as readable; any barrier on an overlapping buffer, a copy into it and the list's reset end the note; a buffer the barrier left writable too (access after has unordered access) ends at the next dispatch or draw that stores. The selector line distinguishes barrier-proof candidates before the quiet/layout checks from admissions. `VICTORY_INDIRECT_PATH_CENSUS=1` separately counts host ExecuteIndirect recordings by argument backing and maximum record count, including merged runs; neither is a GPU completion receipt (`indirect/straight.rs`, `list::proved_words`, `draw::State::proved_barrier`). | toggled_off! |
| VICTORY_BATCH_PAST_WAITS, VICTORY_BATCH_PAST_TEXTURES | not set | groups that need no wait / texture-only groups leave an open clamp batch alone | toggled_off! |
| VICTORY_CUT_WRITES | not set | also cut the host list after a bottom-of-pipe value write | once (== "1") |
| VICTORY_CUT_WAITS, VICTORY_SPLIT_WAITS, VICTORY_QUEUE_WAIT | not set (on) | 0: lists are not cut at waits for memory values (queue::cuts) | once |
| VICTORY_ROOT_DEDUPE | not set (on) | leave out root argument and vertex/index calls the host list already has | toggled! |
| VICTORY_FIXED_STATE_DEDUPE | 1 (code default off) | leave out identical topology, explicit blend factor, stencil reference and depth bounds; cache the depth-bounds COM interface per recording | once |
| VICTORY_BIND_CACHE | not set (on) | 0: set targets every time | once |
| VICTORY_INDIRECT_WINDOW | 1 | windows of clamped indirect records | once (== "1") |
| VICTORY_INDIRECT_BATCH | 2 | 0 none, 1 batches, 2 batches kept past dispatches until a wait (unset: 1) | once |
| VICTORY_INDIRECT_BATCH_KEEP | on | 0: a straight execution under the title's wait ends the open clamp batch, as before 24/12 | toggled! |
| VICTORY_NATIVE_DRAW | not set (off) | tables as runs of indices in one buffer (draw/native.rs) | once (== "1") |
| VICTORY_SCISSOR_TEST | not set | "full": every scissor widened (experiment) | once |
| VICTORY_ASYNC_COMPUTE | not set | compute title lists on the compute queue (needs the late wait; see section 7 for two entries that disagree about THIN) | asked() in host/async_compute.rs |
| VICTORY_ASYNC_READS | not set | with ASYNC_COMPUTE: a texture both queues only sample does not order them (never run in the game) | reads_on() in host/async_compute.rs |
| VICTORY_LIST_HOLDS, VICTORY_TABLE_LEAN, VICTORY_LIST_SUMMARY, VICTORY_RECORD_BEHIND, VICTORY_PLACED_BEHIND | 1 each | act at the edges of this stage (holds of dynamic slots, table making, summary at close, close done by the send thread, placed copies); described in 03, 04, 05 | each in its own module |
| VICTORY_NULL_DRAWS, VICTORY_NULL_COMPUTE | not set | ab builds: no draw or indirect (or no dispatch) reaches a host list; the picture goes black | toggled_off! |
| VICTORY_BARRIER_TEST | not set | diagnostics: "groups" leaves enhanced groups out | diagnostics |
| VICTORY_LIGHT_LOCKS | not set | List.state and other Light locks become spin locks | once, never flipped |
| VICTORY_TWIN_COPY | not set | the raw twin of a raw buffer view (the lists' own view heap) is copied from the view's slot, not made again | toggled_off! |
| VICTORY_FOUND_BIG | not set | a thread remembers its buffer finds in 8,192 places, not 1,024 | toggled_off! |
| VICTORY_BURN_LIST | not set | ab builds: spin burned per recording, for slope measurements | toggled_off! |

Not set in the launcher and not read here: VICTORY_THIN with 0 or unset is the
plain form.

## 7. Invariants and races

Invariants:

- The title's inline command code must never write packets itself: List.put and
  the four limits stay 0 so every check fails and each command is a call.
  The test list.rs::tests::every_inline_command_falls_back_to_the_table pins it.
  Layout asserts pin put at 0x18 and the shadow end at 0x560.
- A list is recorded by one thread at a time and not submitted while it records.
  `host_list` and `cut` rely on that for their `&mut List` casts. In the thin form the
  back list is recorded by one list thread at a time (Inner.scheduled).
- A host list is open only between its first command (or fresh_list) and its
  close; a list the title submits again without a reset runs closed and empty
  (close_if_left_open).
- Every submission of a list has run before the title resets it ("submissions
  are waited for"): reset clears uploads and resets the host list without a
  fence. A list the title runs a second time without a reset reads dynamic
  slots others may have taken (shortcut in State::tables_done, logged once:
  id E-GPU-DRAW-LIST-RAN-AGAIN-AFTER).
- Descriptor slots, constants, upload memory and indirect arguments stay as
  they are until the list has run; objects named stay alive until then. Breaking
  this makes thin read changed data (section 4.3).
- A translation made before the submission may have read descriptor records the
  title wrote again before it submitted. With VICTORY_THIN_VERIFY a recording is
  not done until the records it read are read again at the submission and are
  the same (else it is translated anew); the card never runs a list that was
  not looked at again. Without it (code default) the fault returns: some 10
  vanishings in 108 s with six list threads.
- Once `cut` has made parts, the State goes with the last part; `tables_done` skips
  lists with earlier parts. A new host list after a cut has nothing set: `State::replay`
  sets topology, targets, viewports, scissors, blend, stencil, depth bounds; the
  next draw sets pipeline, root signatures and heaps; root arguments and buffers
  are set by every draw anyway (host_pipeline = 0, forget_roots).
- Everything that records behind State's back (ambient passes, indirect passes,
  DLSS EXTERNAL work) must call forget_roots or cause replay, or root dedupe
  would skip a call against a stale cache (dedupe.rs header).
- The title's bottom-of-pipe writes are stored when the host list has run, not at
  their place. Waits in the title's queues are honoured only through the cut
  mechanism and the queue line (05).
- A recording abandoned (reset or released without submission) must not run any
  further: translate honours only CLOSE, RESET and UPLOAD. UPLOAD must still be
  taken so the block is freed.

Known shortcuts in this stage (each marked "shortcut" in the code):

- A bottom-of-pipe write before a wait is done when its part has run, not at its
  place (cut). A queue waiting for it starts later than on the console.
- If no host list can be made for the part after a wait, the wait moves to the
  start of the part (cut; warning id E-GPU-LIST-HOST-LIST-PART-AFTER).
- A list named twice in a submission that waits for values runs once
  (E-GPU-LIST-LIST-NAMED-TWICE-SUBMISSION).
- Barriers: whole resources only, from the tracked state; subresources are not
  told apart; split begin halves dropped (host_barrier).
- Enhanced barriers: a texture group is read only if it holds one barrier; flag
  values are D3D12's, the console's header is not compared (enhanced.rs).
- Signatures that change root arguments in ExecuteIndirect and indirect mesh
  dispatches are dropped (execute_indirect, dispatch_mesh_x).
- Without VICTORY_THIN only: the render target views after a cut are made again
  from the descriptors as they are now (State::replay). With it the handles
  name the copies taken at the call, which stand until the recording ends.
- Newer-layout slot 0x470 (list slot 142) is ignored; purpose unknown.

Known faults and open questions in this area (findings.md, tried.md):

- The vanishings (hair, plants, geometry for one frame) of 30/11 and 1/12: the
  launcher's own ones are solved. In findings.md (the end, 1/12): they stop with
  VICTORY_THIN=0 (th1, th0: 0 of 3,076 frames, ferns absent 0 of 6,480) at
  35.7 ms p50 against 22-23, with VICTORY_THIN_THREADS=1, 2 and 3 (tt1, tt2, tt3)
  and with VICTORY_THIN_AFTER=1 (removed; ta1: 0 of 4,536). VICTORY_THIN_LOOKED
  (removed; lk1, lk2) showed the cause: the title writes descriptor records
  again between the translation of a list and its submission (79 lists a
  second), so a draw got another draw's constants or views. Few threads hid it
  because they never run ahead of the title. VICTORY_THIN_VERIFY (vf3) mends it:
  0 of 4,546 frames, ferns absent 0 of 6,480. The flicker the added switches
  (EARLY_SIGNAL, MARKS) cause is a different one and open (part 06; a landing
  over memory the title gave to a new frame).
- VICTORY_LATE_WAIT_LISTS=1024 breaks the picture (gv1). Not this stage, but it
  changes how many lists are in flight.
- findings.md "The flicker and the frame, 30/11": the count of tables and the
  list threads' CPU (State::tables is 62 %).
- VICTORY_ASYNC_COMPUTE: the findings.md section "VICTORY_ASYNC_COMPUTE: the
  title's compute queues on a real compute queue (+0.6 ms, off)" says in one
  line that it "needs the late wait and is a no-op with VICTORY_THIN=1" and in
  another that it "works with VICTORY_THIN=1 since" (ac2, 29/11). The code
  (async_compute::on needs cuts or the line; thin::pin_direct and Front.direct
  exist for it) agrees with the later line. Measured +0.62 ms p50: off.
- Pools and memory: a host list let go gave the driver's memory nothing back
  (findings.md "New card memory waited for, and the idle list pool"); shared
  allocators cut private bytes from 5.4 to 0.5 GB (findings.md "The card and the
  memory, audited and cut", gm2); tried.md lists "allocators made anew at a reset"
  and "idle host lists let go" as dead ends.
- ROOT_DEDUPE: the idea comes from a fork measured on another card; no number
  for this card (draw.rs root_dedupe doc). The fps line "VICTORY_ROOT_DEDUPE per
  frame" shows what it saves.
- docs/bug-journal.md has one entry in this area: the BVH compacted-size
  overlaps (VICTORY_BVH_SIZES_SYNC), detected by thin.rs note_dispatch.

## 8. How to look at it

Log lines (grep the exact words in the log under %LOCALAPPDATA%ictorylogs):

- "list calls are written down and translated by threads of ours (VICTORY_THIN=1)":
  once, at start, with the thread count.
- In a flight record, the per-second counters `thin.after_submit_once_us`,
  `thin.after_submit_behind_us` and `thin.after_submit_anew_us` (chunks, and
  their microseconds): chunks that ended after the title's submission (on the
  chain) because their stream holds words that run once, because the threads had
  not reached them, or because a record had changed. `line.stand_lists_us` and
  `line.stand_lists_ready_prefix_us`: the line's stands for a translation, and of
  them those with the oldest submission's first list translated already.
- "list calls translated by threads of ours per frame (VICTORY_THIN)": calls,
  ms of all threads, lists, pieces (chunks), "left in the middle".
- "VICTORY_ROOT_DEDUPE per frame": root calls recorded and left out.
- "barrier calls per frame (VICTORY_JOIN_BARRIERS)" and
  "barrier calls per frame (VICTORY_BARRIER_PRECISE)".
- "host lists given back since the start" (diagnostics, every 5,000): let go not
  run, pool full, over bytes, kept, idle now.
- "new host lists for the title's lists left open per frame".
- "frame presented (since the last line: draws and dispatches, and those run on
  the host)": draws, drawn, dispatches, dispatched at power-of-two frame numbers.
- The fps line: "... draws/frame, dropped N without a host pipeline (M being made)
  and K indirect (...)".
- "a list is cut at a wait for a memory value" (first four), "a list waits for a
  memory value" (first twelve).
- Warning ids from this stage: E-GPU-LIST-HOST-COMMAND-LIST,
  E-GPU-LIST-HOST-LIST-PART-AFTER, E-GPU-LIST-LIST-NAMED-TWICE-SUBMISSION,
  E-GPU-LIST-INDIRECT-EXECUTION-DROPPED-FIRST, E-GPU-LIST-MESH-DISPATCH-Y-Z,
  E-GPU-LIST-INDIRECT-MESH-DISPATCHES-DROPPED, E-GPU-LIST-COPY-OUTSIDE-BUFFER,
  E-GPU-LIST-COPY-BETWEEN-STAND-TARGET, E-GPU-LIST-ALLOCATE-UPLOAD-ROOM-LIST,
  E-GPU-LIST-THIN-ALLOCATE-UPLOAD-LIST-RECORDING,
  E-GPU-LIST-THIN-ALLOCATE-UPLOAD-ROOM-LIST,
  E-GPU-LIST-THIN-THREAD-LESS-TRANSLATE-LISTS, E-GPU-DRAW-LIST-RAN-AGAIN-AFTER,
  E-GPU-DRAW-DRAW-WHOSE-DESCRIPTOR-TABLE, E-DRAW-DISPATCH-NO-PIPELINE.
  The docs/errors.md says what to do about a WARN.

Probes and switches for looking:

- VICTORY_THIN=0 against 1 is the first A/B for any recording fault.
- VICTORY_BARRIERS=full and VICTORY_BARRIER_TEST=groups (diagnostics) for the
  barrier path; VICTORY_BARRIER_PRECISE is not a fix (tried.md).
- Diagnostics builds: `HostList::note_op` marks every command (op_text lists
  slots and roots), VICTORY_GPU_TIMING per command, crate::capture::op for
  the recorder (WAIT VALUE, WRITE VALUE lines). VICTORY_MARKS opens events.
- ab builds: VICTORY_AB=<seconds>,<switch>... flips toggled switches inside one
  run (docs/measuring.md). VICTORY_NULL_DRAWS / VICTORY_NULL_COMPUTE show what is
  left of a frame without our work. The flicker probes (what each list drew as
  the card counted it, and others) are a patch outside the tree: part 10, section 5.6.
- Replay (docs/replay.md) is for passes of ours on the card; a change of this
  recording code needs the game (AGENTS.md).

Tests that cover this area (cargo test -p victory-gpu):

- list.rs: every_inline_command_falls_back_to_the_table,
  a_title_list_takes_a_host_list_at_its_first_command,
  idle_list_budget_scales_with_ram_and_pressure, resolve_queries_rejects_overflowing_offset,
  a_box_spans_the_footprint_only_when_as_large, a_subresource_is_its_level_halved.
- list/thin.rs: every_recording_method_is_written_down, a_stream_gives_back_what_was_written,
  external_work_is_taken_out_once, a_target_is_the_one_at_the_call,
  size_query_tracks_root_state_across_pipeline_switch.
- list/enhanced.rs: tests for needs_wait, wait_needed, plan, Scoped words.
- draw.rs and draw/: batch_tests, cbv_tests, heap_sweep_tests, heap_range_tests
  (`draw/heap_buffers.rs`), warm_tests (`draw/heap_buffers.rs`), record_hash_tests
  (`draw/ready.rs`), thread_tests (`draw/dispatch.rs`), interface_tests
  (`draw/interface.rs`).

## 9. Costs

From findings.md and tried.md; each figure is from the run named, on an RTX
4070 SUPER with a 16-thread CPU, and the figures overlap.

- Before the thin form (thin.rs header): 45,000 to 60,000 list calls a frame,
  3.5 us each translated in the call = 160 to 190 ms of CPU a frame on the five
  recording threads; recording took 55 of 65 ms of the frame. After
  (findings.md table "What | Frame before | after"): frame 75 to 68 ms with
  eight threads.
- List threads today: 85 to 95 ms of CPU a frame over six threads, 62 % of it in
  State::tables (tried.md "What holds the frame"; findings.md us1, us2, us5: 6,000
  fresh tables, 40,000 named slots a frame). One ms of list-thread CPU costs
  0.02 to 0.03 ms of frame (burn30c, burn30d; burn1: +25 ms of CPU = +0.76 ms).
  VICTORY_LIST_FEWER cost 4.4 ms; THIN=0 costs 35.7 ms p50 against 22-23.
- VICTORY_THIN_THREADS 8, 4, 6: p50 30.5, 29.9, 29.8; p95 39.4, 44.0, 38.7
  (thin8, thin4, thin6 of 28/11); the launcher uses six.
- VICTORY_LIST_HIGH: -0.64 ms (cpuf2, 92 pairs), -0.59 (vm1, 87 pairs).
- VICTORY_JOIN_BARRIERS: -0.10 ms median, -0.70 p90 (nv6, 29 of 49 pairs);
  replay5: 2.4 of 79.5 ms (2,490 calls joined).
- VICTORY_IDLE_LISTS_WIDE: -0.30 ms median over 134 pairs (idlewide-1128-0500);
  mapped-memory waits 27.1 s to 9.4 s (wide1b-1128-0522).
- Shared allocators: recording 1,000 lists took 4.7 ms against 12.6 in a probe
  outside the layer; private bytes grown 0.5 GB against 5.4 (ntm2, gm2).
- Host lists made new: 104 a frame cost 21.2 ms (run 61, list.rs Idle comment),
  the reason for the idle pool.
- Indirect clamps with batches: 84.6 ms replayed frame, 75.3 with 133 passes (a
  capture), 77.7 with 980 (`draw/indirect.rs` batches doc); BATCH_PAST_WAITS -0.15 ms
  (clampab2, off).
- BARRIER_PRECISE: submit signal 36 to 26 ms but p50 34.0 to 35.6 and p95 47 to
  68 (bt0/bt3), and -0.06 +-0.06 with the native draws (findings.md): off.
- NATIVE_DRAW: mean 21.1 and 21.3 on against 20.1 off (gq0, gq1, gq1b); off.
- ROOT_DEDUPE: not measured on this card (draw.rs doc). The fps line counts the
  calls it leaves out.
- Per draw today: about 1.9 us of frame a draw (f60cut-1201-0133), 4,200 to 4,850
  draws a frame in that run. Dispatch and thin translation costs per call:
  not measured separately beyond the "list calls translated" line.
