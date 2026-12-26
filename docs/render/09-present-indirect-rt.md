# Present, upscaling, indirect work, ray tracing and our own passes

One part of the map of how a frame of the title is rendered by this layer. Read
[01-frame-and-threads.md](01-frame-and-threads.md) first for the threads and the frame clock's place in the whole.
This file covers what happens at the end of the frame (the present) and the work of ours that is recorded beside the
title's own: the DLSS upscale, frame generation, the argument clamp for indirect execution, the stand-in for the
title's indirect light, and the memory by address that the title's ray-tracing builder needs.

True of the tree on 2026-12-01 (branch `claude/fps30-integ`). A statement that is a reading and not a fact seen in
code or a log says "inferred". Nothing here was run: the file was written from the code and the docs.

Other parts: [02-recording.md](02-recording.md), [03-descriptors-and-constants.md](03-descriptors-and-constants.md),
[04-memory-copies.md](04-memory-copies.md), [05-submission.md](05-submission.md), [06-landing.md](06-landing.md),
[07-textures.md](07-textures.md), [08-pipelines-and-shaders.md](08-pipelines-and-shaders.md),
[10-tools-and-debugging.md](10-tools-and-debugging.md).

## 1. What it is for

The title has no swap chain. It sets a frame interval, waits for a frame origin, and hands us the resource it wants
shown. This part turns that into a window on a PC: our clock paces the title, our presenter composes the title's
planes into a back buffer and calls `Present`, and our passes change or add to what the title's own command lists do
on the way.

Five things live here, each with its own entry point, and they share one frame:

- **A. The clock and the present.** `frame.rs`, `queue.rs`, `host/meter_window.rs`, `host/present.rs` (the presenter), `compose.rs`, `hdr.rs`,
  `host/send_thread.rs`, `frames.rs`.
- **B. Upscaling and frame generation.** NVIDIA DLSS in place of the title's FidelityFX upscale (`dlss.rs`,
  `streamline.rs`), DLSS Frame Generation (`fg.rs`, `streamline/abi.rs`, `streamline/runtime.rs`), Reflex.
- **C. The argument clamp** for `ExecuteIndirect` (`indirect.rs`, `indirect/*`). "Indirect" here means indirect
  execution, not indirect light.
- **D. The stand-in for the title's indirect light** (`ambient.rs`), and the other compute passes of ours that are
  recorded into lists.
- **E. Ray tracing.** With `VICTORY_RT_HOST=1` (set by `play-defaults.txt`) and every walk covered (by the
  replacement pack, or by the translator from the player's files, `VICTORY_RT_AUTO=1`), the host builds D3D12
  structures in place of the title's builder (`bvh.rs`, `rt.rs`, `rt/`) and the programs that walk them query them ([rt-host-plan.md](../rt-host-plan.md)). Without it the launcher leaves the title's builder
  out (`VICTORY_BVH_BUILDER=0`); with `1` there, the title's own builder and traversal run as translated shaders on
  title memory by address (`memory.rs`).

`VICTORY_DRAW_BIND_LEAN=1` also reuses the pipeline already checked by the
indirect call and borrows cached signatures for common command strides.
Merged runs still own their signature and buffer; the argument clamps and
resource holds are unchanged.

RT native build recording reserves its checked scratch upper bound before
publishing a new map generation or recording input passes. Failed reservation
refuses the affected tickets without removing a newer generation. Rehydrate
and fallback backing decisions recheck their captured generation under MAP.
Preflight capacity can exceed actual admitted scratch; unused/oversized new
allocations are not retained as spares. This is not a proof of full
record-to-submit publication or completion ordering.

## 2. Where it sits

### 2.1 Input and output

| Piece | Input (from) | Output (to) |
|---|---|---|
| Frame clock | the title's device methods behind `frame::set_interval`, `frame::schedule` and `frame::wait` (title thread) | a token (the frame number) the title hands back with its submissions and its present |
| Present | the title's `Present` on a queue: planes with resources and colour spaces (title thread) | a job in the submission line; then a copy or draw into the back buffer on the host queue; then `IDXGISwapChain::Present` |
| DLSS | the title's FidelityFX dispatch: colour, depth, motion, exposure, output, jitter, camera (title thread, or the thread that translates the list) | NGX or Streamline commands recorded into the title list's host list, writing the output texture |
| Frame generation | the upscale's depth, motion and camera, the present's two planes | Streamline tags and options for the frame; the generated frames come out of the proxy swap chain |
| Argument clamp | an `ExecuteIndirect` translated from a title list (list thread) | a clamped copy of the records in a scratch buffer of ours; the execution reads that |
| Ambient stand-in | a dispatch of a program the layer recognises (list thread) | compute passes recorded right after it, rewriting its output image |
| Memory by address | a draw or dispatch whose translation reads or writes title memory by raw address | a directory, fault buffer and views bound to it; the arenas the pages live in |

### 2.2 Entry points

Clock (title thread):

- `frame.rs::set_interval`, `frame.rs::schedule`, `frame.rs::wait`, `frame.rs::current`.
- `frame.rs::note_frame_begun` (the measured rate for the title's own "what is my frame rate" question,
  `VICTORY_FRAME_DT_FIX`).

Present, in the order a frame meets them:

1. `queue.rs::present` (the title's call; title thread). With the line on, it takes the planes' host copies
   (`resource::host_copy`) and calls `queue/behind.rs::present`, which queues `Job::Present` and waits at most
   `VICTORY_SUBMIT_FRAMES` presents. Without the line, it calls `queue.rs::show_planes` itself.
2. `queue/behind.rs` (thread `victory-submit`, `Lane::serve`) runs the job: it calls `shadow::next_frame`, then
   `queue.rs::show_planes`.
3. `host/present.rs::Host::present_planes_with` (the presenter; `present_planes` and `present` are thin wrappers that pass
   unknown colour spaces).
4. `compose.rs::Composer::record` and `Composer::record_ui` (two planes, HDR10); `hdr.rs` answers every HDR question.
5. `host/panel.rs` and `host/menu.rs` draw the numbers panel (F3) and the F1 menu on the back buffer after the
   composite.
6. `host/submit.rs::Host::execute_own` (the copy list, sent as a flight of its own) or `Host::execute` (no slot).
7. `host/send_thread.rs::queue_present` (thread `victory-send` calls `Present`) or the presenting thread calls
   `Present` itself.
8. `host/meter_window.rs::Meter::frame` then `frames.rs::presented` (release) or `copystat::presented` (diagnostics): the
   frame-rate lines.

Upscaling and frame generation:

- NGX path (the launcher's): `victory-hle/src/modules/fidelityfx_ngx.rs::ffxDispatch` (queues the job),
  `fidelityfx_ngx.rs::upscale` (the job), `dlss.rs::Feature::new`, `dlss.rs::Feature::evaluate`, `fg.rs::tag_upscale`,
  `fg.rs::tag_planes`, `fg.rs::factory`, `fg.rs::present_start`, `fg.rs::present_end`, `fg.rs::resizing`.
- Streamline path (`VICTORY_DLSS=1` or `VICTORY_FRAMEGEN=1`): `streamline.rs::init` (called from
  `apps/victory/src/run.rs` before the game starts), `streamline.rs::device_made`, `streamline.rs::upscale`,
  `streamline.rs::present_begins` / `present_called` / `present_returned` / `present_ends`,
  `streamline.rs::input_sampling`, `streamline.rs::frame_begins`, `streamline/reflex.rs`,
  `streamline.rs::before_target_draw` (the colour without the interface, Series X). The two copy slots stay busy
  through command-list recording and submission. The host fence covers the copy; the completion fence from
  `slDLSSGGetState` after Present covers Streamline's reads. If neither slot is free, that frame gets no HUDless tag.
  The title's calls are served by `victory-hle/src/modules/fidelityfx.rs`.
- The patch that makes the title render at a DLSS mode's size: `apps/victory/src/upscale.rs` (reads
  `VICTORY_DLSS_MODE` at start).

Argument clamp (list thread):

- `draw.rs::State::execute_indirect` -> `State::indirect_arguments` -> `State::batched` -> `indirect.rs::open_batch`;
  or a window / single clamp: `indirect.rs::bound_ahead`, `indirect.rs::bound`.
- `indirect/batch.rs::Table::place`, `indirect/merge.rs::verdict` and `merge::Run` (joining), `host/indirects.rs`
  (what ran, for a removed-device report).

Ambient and other passes:

- `draw.rs::State::ambient` -> `ambient.rs::after` (after a recognised dispatch); `draw.rs::State::march` ->
  `ambient.rs::clear_march` (before one).
- `ambient.rs::role` (called from `pipeline.rs` and `pipeline/known.rs` at pipeline creation) tags the program.

Ray tracing and memory by address:

- `draw.rs::State::memory_ready` -> `memory.rs::ready`.
- `pipeline.rs::builder_runs`, `pipeline.rs::is_builder`, `pipeline/make.rs::builder_asked`,
  `pipeline/make.rs::skip_flags`.
- `victory-hle/src/modules/bvh_builder.rs` (`VICTORY_RT_NATIVE=1`: the title's own builder DLL, interposed and
  counted).
- `memory.rs::needs_size_sync`, `memory.rs::record_synced_sizes` (called from `queue/behind.rs`).

Other passes of ours recorded into lists (not described here, see the part named): the card compare and the steps'
fills (`host/card_work.rs::make_card_work`, `host/card_steps.rs`; [05-submission.md](05-submission.md)), the keep-awake dispatch
(`host/awake.rs`), the in-place heap probes (`inplace.rs`).

## 3. Threads

| Thread | What it runs here | Locks and waits |
|---|---|---|
| Title thread (the one that calls the device and queue) | `frame::wait` (sleeps to the next tick), `queue::present`, the call that records the DLSS dispatch into the list | `CLOCK` (brief). At a present with the line on: `LANE.wait_presents(frames_most())`, so it waits until at most `VICTORY_SUBMIT_FRAMES` (1) presents are in the line. Before that wait it drains `DEFERRED_SIZE_SYNC` (BVH size syncs) |
| List threads (`victory-list-N`, `VICTORY_THIN_THREADS`, 6 in the launcher) | translate the title's list calls: the indirect clamp and batch, the ambient passes, the DLSS evaluate and the frame-generation tags (they are closures `crate::external` runs on the thread that records the list), `memory::ready` | the lock of `memory::MEMORY` (one mutex, see 7), the `TAGGED` mutex of `fg.rs` in `tag_upscale`; with Streamline the `calls()` mutex shared with the present. Without `VICTORY_THIN=1` the title's own recording thread does this at the call (stated in `external.rs` and `ambient.rs`) |
| `victory-submit` (the line's thread) | prepares and sends submissions; with `behind::on()` it also runs the present job: `present_planes_with`, the composer, `execute_own`, and (when not queued behind) `Present` itself, `fg::present_start` / `present_end`, the Streamline begin and end | `Host.presenter` mutex held across the whole of `present_planes_with`; the line lock in `execute_own`; `send_thread::wait_presented` (waits for the send thread's last `Present`) before it asks the swap chain for a back buffer |
| `victory-send` | sends submissions; with `VICTORY_PRESENT_BEHIND` calls `swap_chain.Present(0, 0)` in order, after the jobs handed over before it (the present's copy is one of them) | takes none of the host's locks except a brief one; `PRESENT_RAN` / `IDLE` wake the waiters; `queue::release_present` lowers the line's count of presents in the air |
| `victory-pace` (only with `VICTORY_FRAME_PACER`) | waits for the card to finish each composite, holds it to its beat, copies it to the back buffer and calls `Present`, on a queue of its own (`host/pace_thread.rs`) | none of the host's locks; the presenting thread waits for it (`Chain::flush`) before a resize or the chain's end, and for a free picture (`Chain::take`) |
| `victory-window` / `victory-caption` | the window's message loop; the caption text | none that matter here |

Who waits for whom:

- The title thread waits for the line's last-but-one present to be sent (bounded by `VICTORY_SUBMIT_FRAMES`).
- `victory-submit` waits for `victory-send` to have called the previous `Present` before it reads the back buffer
  index (`wait_presented`). Without `PRESENT_BEHIND` it instead waits for every job handed over (`wait_idle`) and then
  calls `Present` itself, so `Present`'s own wait (the swap chain's vertical sync and queue depth) stands on the
  line's thread.
- A resize waits for everything: `settle_now`, `wait_presented`, then `ResizeBuffers`.
- With frame generation (fg.rs path) `fg::present_end` calls Reflex's sleep for the next frame on whichever thread ran
  the present, with the `Control` lock held (see 7, surprising points).

## 4. Data, and where the bytes are

### 4.1 Present

| What | Where | Who moves it |
|---|---|---|
| The presented plane (base) and the interface plane (overlay) | the host textures of the title's resources (`resource::host_copy`), in the card's memory | nobody at the present: the title's lists wrote them. `queue::present` takes the texture and the state the lists leave it in. With `VICTORY_THIN` the state is not known yet (`u32::MAX`); the job reads `HostTexture.state` when it runs |
| Back buffer | swap chain buffers, `BUFFERS = 2`, flip-discard, no sync interval; size is the base plane's size; format `R8G8B8A8_UNORM` with two planes, `R10G10B10A2_UNORM` in HDR10, else `swap_format(plane format)` | one hop, on the card: a pixel-shader draw of both planes into it (`Composer::record`), or `CopyResource` for one plane in SDR |
| The copy list | `Presenter.copy` (one list, used when no slot) and `Presenter.ahead` (a list per present in the air, each with the fence it flew at; one is reused when `flown <= FINISHED`) | recorded and sent by the presenting thread; the list is a flight of its own (`execute_own`) so it is landed with the others |
| The composer's descriptors | one shader-visible heap of two SRVs per slot (`compose_slot = slot + 1`, 0 for the single list) | CPU writes the two SRVs at each present into the slot's own heap; reuse is safe because the slot is chosen by the fence |
| An interface plane of another size (2160p plane, 1440p output) | the composer's pixel shader scales it into the back buffer | with `VICTORY_FRAME_GEN_UI` one more SDR draw scales it into `UiScaler.target` (RGBA8, back buffer size). Both DLSS-G tag paths use the scaled target in place of the original interface. No CPU copy |
| The numbers panel | a box of text in a buffer in the card's memory, remade twice a second | copied onto the back buffer by `panel.draw` (diagnostics builds also record its time). Drawn after the composite, so saved frames and the recorder see the title's own picture |

No byte of the picture crosses the bus at a present. The only CPU work is descriptor writes and list recording.

Key structures:

- `host/meter_window.rs::Presenter`: `swap_chain`, `width/height/format` (a change calls `ResizeBuffers`), `copy`, `ahead`,
  `composer: Option<Composer>`, `panel`, `menu`, `meter`, `hwnd`.
- `queue.rs::Shown`: `frame` (the present's number), `resource`, `spaces: [u32; 2]` (the title's colour space for each
  plane; `hdr::UNKNOWN_SPACE` unless `VICTORY_HDR` is asked).
- `frame.rs::Clock`: `start`, `interval`, `first` (ticks keep counting across interval changes). `LAST[3]`: the last
  tick each event kind (origin, vblank, flip) ended on, so two waits for one kind never end on one tick. `FRAME`:
  tokens, one per origin wait that made a frame.
- `hdr.rs`: `asked()` (the switch), `display()` (the primary monitor's nits, only if it reports G2084/P2020),
  `active()` (both), `passthrough(space, format)` (a lone plane already in PQ is copied, not converted).

### 4.2 DLSS and frame generation

- Colour, depth and motion at the render size, exposure (a 1x1 texture unless auto exposure), and the output at the
  display size: host textures in the card's memory, moved to the states DLSS reads (`NON_PIXEL_SHADER_RESOURCE`; the
  output `UNORDERED_ACCESS`) by `external::Work::texture`, and back to the title's states by `Work::put`. Nothing
  crosses the bus.
- `dlss::Feature` (NGX): the history lives in NGX's own card memory. It is made at the first dispatch from `Create {
  render, output, flags }` and made again when that differs. `Flags`: hdr, low-resolution motion, jittered motion,
  inverted depth, auto exposure (read from the title's context flags).
- `dlss::Inputs`: the title's own per-frame values: jitter in render pixels, motion scale, rendered part, reset,
  pre-exposure, frame time. Values NGX would take wrongly are made safe (zero motion scale is 1, bad jitter is 0).
- `fg::Camera`: render size, jitter, motion scale, near, far, field of view, depth inverted/infinite, jittered, reset.
  `fg::constants` makes DLSS-G's projection from it (`fg::projection`).
- `fg::Control` (under a mutex): `on` (DLSS-G's mode as last set), `generated` (frames per rendered frame, at most
  what the card does), `cooldown` (presents with generation off after a resize, 3), `told` / `told_render` (sizes
  DLSS-G was told), `started`, counters for the five-second line.
- `fg::Tagged`: a ring of 8 frame numbers whose upscale was tagged. A tag is used once by `present_start` (`take`);
  `tag_planes` only looks (`contains`).
- The NGX/`fg.rs` integration tags depth and motion in the list ("valid now"). The `streamline.rs` path
  freezes the exact evaluated depth and motion into private GPU copies and tags those at the ordered present
  ("valid until present"). It shares the bounded XeSS snapshot allocator: three pairs for direct ordered
  DLSS-G, held by the recording, submission ledger and present. The SDK completion receipt governs reuse
  and eviction; a successful presenting-queue read with no fence may reuse an identical pair on that queue
  but cannot destroy it. No source is admitted with an unproven resource identity, state, format or queue.
  A HUDless recording likewise owns its copy until its last GPU submission retires; repeats extend the
  write fence and invalidate that target's tag for the ordered present.
- The optional separate HUDless and UI tags must both match the back-buffer
  dimensions (DLSS-G programming guide, section 5.1). If either needs scaling,
  both tags are cleared: an extent crops rather than scales. The actual
  compositor is unchanged; generated frames may interpolate the interface
  until a correctly scaled, fence-owned pair can be supplied.
- A frame is named by the presents asked for before the title recorded its upscale, plus one (`fg::presents_so_far` =
  `queue::presents_asked`). The present's `Shown.frame` is the same counter (`FRAMES.fetch_add(1) + 1` in
  `queue::present`).
- Streamline path: `streamline::Upscale` (context, list, 7 resources with their FidelityFX states, camera,
  pre-exposure, frame time), `Noted` (depth, motion, camera of an upscale waiting for the present), `Planes` (base,
  overlay, size, `hdr_blend`), `Presenting` (the frame index). The SDK token is acquired at each use and kept
  protected through the calls that read its index, with or without optional Reflex markers; a borrowed token is
  not retained across `Present`. The exception is `slReflexSleep`: in SDK 2.14.16 it does not read that mutable
  index, so it releases the token lock before sleeping and lets the preceding frame's markers finish.
- Frame generation is ready only when both `slSetConstants` and the resource tags succeed for the frame.
  Successful tags cannot replace rejected camera constants. Either failure retains its warning.
  The latest actual submission wins, even when recording IDs arrive in reverse order. A missing or repeated
  recording invalidates the previous candidate. Repeated/regressed present indices bypass generation, and
  an SDK refusal to switch OFF on invalid inputs cancels the present. The HUDless selection consumes all
  preceding submitted copies, checks the target identity and dimensions, and retains the target until selection.
- With `VICTORY_SLFG_CAMERA=1`, the title's dispatch thread samples the camera window through the existing
  `fg::sample_view` reader. FG uses a proven current view and the actual projection of the previous accepted
  frame only when the title's previous view agrees with it. Missing/mismatched views, cuts, skipped presents
  and extent changes reset the history; Super Resolution does not use these views. Off pending live validation.

### 4.3 Argument clamp

- Source: the host copy (`Shadow`) of the title's argument buffer, found by `shadow::find_any(address, len)`.
  `args.refresh(list, arguments, len)` brings it up to date for the list ([04-memory-copies.md](04-memory-copies.md));
  the clamp reads it by GPU address. The title's own bytes are never touched.
- Destination: `HostList::indirect_scratch(bytes)`, a device-local buffer (`Host::uav_buffer_queued`), at least 64
  KiB, doubled when it grows. It is left in `INDIRECT_ARGUMENT` after a clamp; the next clamp moves it to UAV and
  back. The list moves it to common once at its close.
- Budget: `HostList::budget()`, a 256-byte buffer per list (the CPU zeroes it; by default a copy of it lives in the
  card's memory, `VICTORY_INDIRECT_CARD_BUDGET=0` keeps it in mapped memory). A 32-bit work count of 2^27 vertex
  instances or threads (a group counts 64 threads, a mesh group 128); the clamp charges it with atomics. The words
  after it carry diagnostics for the frame line.
- Batch: a table of up to `JOBS = 256` jobs (`TABLE = 16 + 16 * 256` bytes, in the list's upload memory), written by
  the CPU as the list is recorded and read by the GPU pass opened before them. Each job is a source (one of `SOURCES =
  4` copies), a kind, a word count, the record's offset, its place in the batch's scratch buffer (`SLOT = 32` bytes),
  and how many executions read it (at most `TIMES = 31`).
- `draw.rs::Window`: copy, kind, stride, step (what the title is seen to walk by, not the signature's stride), base,
  records (at most `WINDOW_MOST = 64`), scratch. `draw.rs::Batch`: table, scratch, `wrote` (a dispatch since).
- Kinds (PC numbering): 0 draw, 1 indexed draw, 2 dispatch, 10 mesh dispatch. Minimum strides 16, 20, 12, 12.

### 4.4 Ambient stand-in

- `Pass` (made once, `ambient.rs::pass`): one root signature inside the HLSL, ten compute pipelines (keep, mean,
  place, gather, the two gather halves, raise, smooth, typical, air, reflect) and two optional (march clamp, bound),
  and two UAV buffers from `Host::uav_buffer` (device-local): `cells` (the light the visible surfaces send out,
  averaged in 64x36 cells, with the slow mean) and `points` (the estimate as first-order harmonics at 160x90 points).
  `lumas`: a buffer of 4 bytes a pixel, grown as needed, for the smoothing.
- `Views`: the UAV of the image the title's program just wrote, an SRV of the scene's depth (or the heap's null SRV),
  their sizes, slices.
- `Role`: `Resolve` (the diffuse light of the screen probes), `Radiance` (keeps the visible light, runs before any
  estimate), `Air` (the froxel in-scatter), `Miss` (the sky light given to reflection rays that found nothing),
  `March` (clamped before its program, not after), `Probes` (the transparency volume, only with
  `VICTORY_AMBIENT_PROBES`), `MissBound` (never matched by name).
- `KEPT`: set when the first `Radiance` keep ran. No estimate is made before it.
- Where each role's image sits in the title's tables is a set of constants at the top of `ambient.rs` (`LIGHT`,
  `DEPTH`, `RADIANCE`, `AIR`, `MARCH`, `PROBES`, `MISS_*`), worked out from translated programs. Not copied here.
- All of it stays on the card. The CPU writes 16 to 20 root constants per pass.

### 4.5 Memory by address (ray tracing)

- The **directory**: one entry per 64 KiB page of title address space (copy number, offset in it). CPU memory of ours;
  a copy on the card is what shaders read. Entries only go from empty to filled.
- **Copies**: `Memory.copies` (numbered, at most 4095); a page that lies in a title buffer is in that buffer's copy. A
  page outside buffers is in an **arena**: 64 MiB chunks. With `VICTORY_BVH_ONE_ARENA=1` one reserved resource of 31
  chunks (1,984 MiB) in the card's memory, backed by `UpdateTileMappings`, with direct dirty uploads of changed dword
  runs (no write watch).
- **Faults**: a buffer shaders write the page numbers they found empty into; read back once a frame, so the page is
  there next frame. A page not there when a shader touches it is a lost access (the read gives 0, the store is
  dropped).
- `memory::ready(list, heap, addresses, written, constants, use_, threads)` makes ready what the dispatch can name:
  256 KiB from each root view outside buffers (all of a packed structure there), 4 MiB from each written view, the
  page of each root constant that is an address, the first page of each structure the list's upload memory names.
  `Use::Builds { back }` or `Use::Reads`.
- What comes back to title memory: only what the builder stores in title buffers of at most `BACK = 256 KiB` (sizes
  the title reads). Structures and scratch stay on the card.
- Constants: `FAULTS = 128` pages a frame, `FAULTS_ALL` 2048 a run (`VICTORY_BVH_FAULTS_ALL` or
  `VICTORY_MEMORY_FAULT_PAGES`), `MOST` 3 GiB of pages, `SWEEP` frames to look at pages again, `SPARE` 1024 free
  pages.
- The layout of the structures is in [../fork-ray-tracing.md](../fork-ray-tracing.md).

## 5. Step by step

### 5.1 One frame of the clock and the present

1. The title calls `frame::set_interval` once (and again if it changes it). A new `Clock` starts from the last tick
   handed out. `VICTORY_FRAME_INTERVAL_MS` (launcher: 16.667) or `VICTORY_FRAME_INTERVAL_US` replaces the title's
   interval. The loader also patches the title's own rate to match (`victory-loader/src/frame_rate.rs`).
2. The title waits for the frame origin: `frame::wait` computes the next tick (`next_tick`), sleeps to it (a wait that
   is late ends at once on the tick that passed, unless `VICTORY_LATE_WAITS=1`), and for an origin wait that made a
   frame writes the token (`FRAME + 1`) into the title's variable. Then `streamline::frame_begins`, `pace::begun`,
   `note_frame_begun`.
3. The title records and submits (see 02 and 05). Its upscale dispatch becomes a closure in its list (5.2).
4. The title calls `Present`. `queue::present`: with the line on it skips the settle (the present goes into the line);
   else it settles flights and releases held queues. It takes `frame = FRAMES + 1`. With `VICTORY_HDR` it reads each
   plane's colour space. With Reflex marking it binds the present to its frame. At power-of-two frames it logs "frame
   presented (since the last line..." at info.
5. With the line on: `take_copy` for each plane (host copy and state), then `behind::present`:
   `LANE.push(Job::Present)`, `wait_presents(frames_most())` (all presents if a BVH size sync is pending, after
   settling). The title's thread is free. `crate::quality::frame` runs.
6. `victory-submit` reaches the job in order: `shadow::next_frame`, the state for a thin plane, `IN_PRESENT = true`,
   `show_planes` -> `present_planes_with`, then `host::early_bound`.
7. `present_planes_with`: read the descs; build the plane views (`compose::view`); decide HDR (`hdr::active`,
   `passthrough`); pick the format; take the `presenter` mutex; make the swap chain at the first present
   (`Host::presenter`: factory, `fg::factory` proxy when frame generation is on, else
   `streamline::swap_chain_factory`'s proxy when that is on, which also gets `DXGI_MWA_NO_ALT_ENTER`; the window is
   the title's if it made one); make the composer for two planes or an HDR conversion (a failure shows the base plane
   only, or nothing for a lone plane that had to be converted).
8. A size or format change: `fg::resizing`, `settle_now`, `send_thread::wait_presented`, `streamline::resizing`,
   `ResizeBuffers`; the composer is dropped if the format changed; the HDR colour space is set again.
9. `send_thread::wait_presented`; `GetCurrentBackBufferIndex`; `GetBuffer`. Choose a list: a free one of
   `Presenter.ahead` (or a new one) when `late_free_present()` and no readback is wanted now, else `Presenter.copy`.
10. Record: transitions of the planes to pixel-shader-readable and of the back buffer to render target;
    `Composer::record` (full-screen triangle, both planes, optional HDR constants); the frame-generation planes
    (`fg::tag_planes`, with the scaled copy of `record_ui` if asked); transitions back; or, for one plane in SDR,
    `CopyResource`. Then `panel.draw` and `menu.draw`. Back buffer to `PRESENT`. Close.
11. `execute_own` (a flight of its own on the line, `p.ahead[i].1 = flown`) or `Host::execute`.
12. `fg::present_start` (DLSS-G mode and the frame's markers) and `streamline::present_begins` (Streamline path).
13. The call. `behind` (slot, no Streamline presenting, no frame generation, `send_thread::present_behind()`, queued):
    `queue_present` puts it behind the jobs on the send thread and the presenting thread goes on. Else: `wait_idle`,
    `Present(0, 0)` here, inside `freeze::call("Present")`. With the frame pacer (5.1.1) neither: `Chain::hand`
    queues the frame for `victory-pace` where `queue_present` would queue the `Present`.
14. `streamline::present_ends`, `fg::present_end` (end marker, DLSS-G state, the five-second line, Reflex sleep for
    the next frame), then `panel.frame`, `menu.frame`, `meter.frame` (frame-rate lines).

### 5.1.1 The frame pacer (`VICTORY_FRAME_PACER`, off by default; the player's choice)

A finished frame that came early is held until the beat, so long and short frames come out even; it adds about 7 ms of
delay on average (15 at p95, never more than half a beat: 29 ms at most on the three newest sessions) on the recorded
sessions. Three intervals in a row of 2.5 beats or more are a new pace, learnt anew. Controller: `pacer.rs` (times in, release time out, unit
tested); what it was chosen from and its figures: [../findings-frame-pacer-2026-12-22.md](../findings-frame-pacer-2026-12-22.md);
offline: `scripts/lab/pacer-sim.py`. Thread: `host/pace_thread.rs`.

- **The swap chain is on a direct queue of the pacer's own** (high priority). A `Present` held back on the host's queue
  would sit behind the next frame's lists, or starve the card if the send thread held it.
- Steps 9 to 11 compose into one of three pictures of ours (common state, the back buffer's size and format) instead of
  the back buffer. `victory-pace` waits for the composite's fence (the frame is *ready*; the fence's value from
  `execute_own_fenced`, not the flight's number: they count apart), holds with a high-resolution
  timer at time-critical priority and a short spin, cuts the hold when the next frame is ready (never two held), copies
  the picture to the back buffer on its queue and calls `Present`.
- **The title is let go at the same moment as without it**: the hand-over is queued on the send thread and the line's
  present stays counted until it runs, as for `VICTORY_PRESENT_BEHIND`. A hold is not in the title's frame.
- While the frames meet a cap (the title's own interval, or the display's refresh where that is longer) nothing is
  held (the clock or the display paces) and the flip tick of `VICTORY_PRESENT_DEADLINE` is applied on
  `victory-pace` instead of the send thread.
- Not with frame generation (frame generation loaded ready but off is not loaded then, so it is turned on at the next
  start), Reflex or V-Sync: the chain is made on the host's queue as before.
- **The screen shows it coarser.** The chain has no tearing flag and `Present(0, 0)`, so there is no variable refresh
  and a present appears at the display's next tick: intervals on screen are whole refreshes (the model:
  `pacer-sim.py --refresh`).
- Statistics: every 5 s an info line `frame pacer, 5 s:` with the ready and the presented percentiles (the `Present`
  calls, not the screen) side by side and the added wait; the F1 menu shows the p95 of both. The layer's own frame times, perf-drop lines and captures stay those
  of the unpaced frames (taken where the frame is composed). `VICTORY_FRAME_PACER_OFF=1` keeps it off whatever the
  menu says: `capture.sh` (unless `PACER=1`) and the launcher's measurement set it, because PresentMon sees only the
  presents.
- Not run in the title yet: what the card's scheduler does with the pacer queue's copy while the host's queue is busy,
  and Streamline's present hook on a chain of that queue, are unverified.

### 5.2 One upscale (NGX path)

1. The title calls `ffxDispatch` (served by `fidelityfx_ngx.rs`). Colour, depth, motion and output must be non-null; a
   null one answers a parameter error and the title's own upscale does not run (this path has none).
2. The dispatch builds `Values` (and the `fg::Camera` if `fg::wanted()`) and queues a closure with
   `external::record(list, job)`.
3. On the thread that records the host list the closure runs `upscale`: textures in their states, `Feature::new` if
   none or the sizes differ, `Feature::evaluate`, `work.written(output)`, `fg::tag_upscale` (constants and the depth
   and motion tags for frame `presents + 1`), then each texture is put back in the title's state.
4. The list is sent as any other; DLSS has recorded its work in it.

On the Streamline path `streamline::upscale` validates the textures (host textures, legal states), refuses a list on
the compute queue (the list is pinned to direct lists; `VICTORY_ASYNC_COMPUTE`), and queues the same kind of closure:
`targets::upscaled`, `note` (frame generation) and `evaluate`.

### 5.3 One indirect execution

1. The list thread calls `State::execute_indirect`. It drops (with a reason in `INDIRECT_WHY`) a builder stage when
   the builder is off, a pipeline that does not match the kind, arguments outside title buffers, a missing host
   signature, mesh draws with `VICTORY_MESH_TEST=skip`.
2. `indirect_arguments`: one record and no count and `batches() > 0`: refresh the copy and place the record in the
   open batch (`batched`); a new batch calls `open_batch` (one compute pass for the table; ends the one before).
3. Else a window (`windows()`, kind not dispatch, one record, no count, the pipeline stores nothing): a record a short
   step after the last one (up to 256 bytes, same step as the window's) clamps that record and the ones that step
   apart after it in one pass: 16 first, then twice as many, at most 64, never past the buffer (`bound_ahead`; the
   tail's garbage charges nothing).
4. Else the call's own clamp (`bound`), also for a count buffer or several records.
5. A clamp pass: UAV barrier (unless `first_wait` says the title's own barrier just before is that wait), scratch to
   UAV, root constants, dispatch of `ceil(records / 64)` groups, scratch to `INDIRECT_ARGUMENT`. After it
   `host_pipeline = 0` and the roots are forgotten (the clamp replaced them).
6. The execution is recorded against the scratch buffer with a host signature of the kind (`host_signature`); or
   joined to the run before it (`merge::verdict`, only with `VICTORY_INDIRECT_MERGE=1`; with it off the verdict is
   counted for the frame line in `ab` builds only: a player's build keeps no run).
7. Anything that may change arguments ends the batch or window: a dispatch (`synced` drops a batch marked `wrote` when
   the title waits or draws; with `BATCH=2` a dispatch alone does not), a draw that stores, a count call, another host
   list (`first_use`).

What the shader does (both forms): per record, draws with a count of `2^23` vertices or more per instance run empty
and charge nothing; instances are cut so `count * instances <= 2^26`; a dispatch with more than `2^20` groups in all
runs empty and x is cut to `WIDEST`; a mesh dispatch over 65,535 groups in x runs empty; the rest of the record is
copied; threads at or past `min(max, count)` return. A record that does not fit what is left of the 2^27 budget runs
empty (`VICTORY_INDIRECT_REST=1`: and takes the rest, so later ones run empty too).

### 5.4 One ambient pass

1. At pipeline creation `ambient::role` looks for the program's name in its container and stores the role on the
   stage.
2. `State::march` runs before a dispatch of a `March` program: `clear_march` holds the gathered in-scatter image to
   `VICTORY_AMBIENT_MARCH` times the room's slow mean luminance (the list's heap, root and pipeline are replaced, so
   the state binds its own again).
3. The title's dispatch is recorded. If `ambient::on()` (a share or a constant is set, or reflections, and
   `!builder_runs()`), `State::ambient` checks the image's format and size against the role and builds `Views` from
   the tables it just bound, then calls `ambient::after`.
4. `after`: no estimate before `KEPT`; no air without `VICTORY_AMBIENT_AIR`; pack up to 20 root constants (share,
   constant, shade strength and radius, depth size, slow-mean follow rate, most, air bound, spread, trust, back share,
   cut, once, V2 numbers, room); UAV barrier; bind our root signature, depth SRV, image UAV and three UAV buffers
   (cells, points, averaged luma).
5. By role: `Radiance` runs keep and mean and sets `KEPT`. `Resolve` runs place and gather (all points by
   default; the experimental `VICTORY_AMBIENT_GATHER_HALF=1` retains unreprojected rows), smooth, typical, raise. `Air` and `Probes` run the clamp
   over the volume. `Miss` runs place, gather and reflect afresh from this frame's depth. `MissBound` runs the bound.
   A UAV barrier follows each.
6. The list's pipeline and roots are forgotten, so the title's next draw binds again.

### 5.5 One builder dispatch (ray tracing on)

1. `builder_runs()`: the builder runs only if every builder pipeline the title made has a host pipeline; if one is
   missing, the ones made are dropped and none runs (all or none). `builder_rests` stops all for two frames after a
   dropped stage.
2. `State::bind` (draw.rs, shader with `SLOT_MEMORY` in its root SRVs): `Use::Builds` for a builder stage or a store
   by address, else `Use::Reads`; `memory_ready` -> `memory::ready`, which makes pages ready, assigns arena pages to
   faults, binds the directory, faults and views. A failure drops the draw ("a shader that reads title memory by
   address without a view heap").
3. At the submission: the compacted-size queries (`GetBVHCompactedSize`) of a burst (8 queries or more, or a zero
   slot) drain and settle first (`VICTORY_BVH_SIZES_SYNC`), so the title reads real sizes. One whose submission waits
   on another queue's fence is settled at the next present (`DEFERRED_SIZE_SYNC`).
4. After landing: what the builder stored in small title buffers goes back to title memory; the faults are read; new
   pages are given places.

## 6. Switches

"Read once" is a `OnceLock`. `toggled!` is on unless the variable is `0`; `toggled_off!` is on only if the variable is
set and not `0`; `asked_for!` is on only for `1`. All three are read once in a release build, and flip live in `ab`
and diagnostics builds when `VICTORY_AB` names them ([../measuring.md](../measuring.md)). The "Launcher" column is
what `Play-VIctory.cmd` sets when the variable is not defined; "not set" means the code's own default applies.

Clock and present:

| Name | Launcher | What it changes | Read |
|---|---|---|---|
| `VICTORY_FRAME_INTERVAL_MS` | set, 16.667 | our clock ticks at that interval whatever the title sets (0: no wait); the loader patches the title's own rate to match | once (`frame::asked`; loader at start) |
| `VICTORY_FRAME_INTERVAL_US` | not set | our clock alone (the title keeps its rate); the A/B runs use 8333 | once |
| `VICTORY_FRAME_DT_FIX` | not set | the loader points the title's frame-rate getter at the measured rate | loader, at start (inferred once) |
| `VICTORY_LATE_WAITS` | not set | a late wait sleeps to the next tick as before | once |
| `VICTORY_TIMER_LOG` | not set | bands of frame-begin intervals every 5 s | once |
| `VICTORY_FRAME_TIMES` | not set | release build: the frame-rate line and the "frame times, ms:" line (target `victory_gpu::frames`) | `toggled_off!` |
| `VICTORY_PRESENT_LOG` | not set | `ab` builds: a performance counter at each present, to a file | once |
| `VICTORY_RELAY` | set, 2 | relay stage; on by default in code. With `VICTORY_LATE_WAIT` unset, stage 3 of the late wait, which is `late_free_present()`: the present is a flight of its own | once |
| `VICTORY_LATE_WAIT` | not set | 0..3, overrides the stage the relay would pick | once |
| `VICTORY_THIN` | set, 1 | the line's thread exists (`behind::on()` follows `thin::wanted()`); list threads translate calls later | once |
| `VICTORY_ASYNC_SUBMIT` | not set | the same line without THIN | once; live in `ab` |
| `VICTORY_SEND_THREAD` | set, 1 | `victory-send` exists | once |
| `VICTORY_PRESENT_BEHIND` | set, 1 | `Present` is called by the send thread, queued behind the copy | `toggled_off!` |
| `VICTORY_FRAME_PACER` | not set; F1 "SMOOTH FRAMES", launcher "Frame pacing" | early frames are held to an even beat on a thread and queue of their own (5.1.1) | once (`pacer::asked`) |
| `VICTORY_FRAME_PACER_OFF` | not set; captures and the launcher's measurement set 1 | the pacer stays off whatever the above says | once |
| `VICTORY_SUBMIT_FRAMES` | not set (1) | presents allowed in the line when a present call returns | once |
| `VICTORY_SUBMIT_DEPTH` | not set (64) | submissions allowed in the line when a submit call returns | once |
| `VICTORY_HDR` | not set | HDR10 swap chain and conversion of every plane but a lone PQ one; needs the display to report it | once (`hdr::asked`, `display`) |
| `VICTORY_HDR_WHITE` | not set (203) | SDR white in nits on the HDR10 chain, 80..1000 | once |
| `VICTORY_UI_LETTERBOX` | not set | keep the interface at an aspect on a wider output (`16x9` or a ratio) | once |
| `VICTORY_PANEL` | not set | the numbers panel (F3 toggles) | once |
| `VICTORY_FPS_LINE` | not set (launcher 2) | the frame rate: 2 letters half seen through, one blended draw in the right corner (`host/fps.rs`); 1 or not set the box at the left; 0 none | menu |
| `VICTORY_SCREEN_SWAP` | not set (launcher 1) | while the window covers its monitor, the swap chain has the monitor's size and the composer scales the picture into it (black around it with `KEEP_ASPECT`), so the system flips our buffers instead of composing them: display p95 31.3 to 26.5 ms, latency to the screen 15 to 8.5 ms (gfs1 against gsc1) | once |
| `VICTORY_MONITOR` | not set (primary) | Windows device name or one-based monitor enumeration index; window placement, borderless origin/backdrop and HDR output selection follow it. Missing names fall back to the primary. | once |
| `VICTORY_VSYNC` | off | interval 1, flags 0 on native presents on either calling thread; SDK frame-generation paths keep interval 0. No tearing flag or timing change when off. | once |
| `VICTORY_DISPLAY_WIDE=host` | not set | read the selected monitor's physical mode, accept only the existing Series X patch's 1440-high sizes (2560–7680 wide, multiple of 8), and resolve the setting to that size before the title starts. Other sizes fail rather than change quality or claim an unsupported native output. | at start |
| `VICTORY_CAPTION` | not set (set by `victory play` from the title's manifest) | the window's caption; the frame rate is added to it | once |
| `VICTORY_KEEP_ASPECT` | not set (the panel 1) | a full screen window of the picture's shape with a black window behind (`lifecycle.rs`) | once |
| `VICTORY_ADAPTER` | not set | the card, by a part of its name (`host.rs` `chosen_adapter`) | once |

Upscaling, frame generation, Reflex:

| Name | Launcher | What it changes | Read |
|---|---|---|---|
| `VICTORY_DLSS` | set, `ngx` | `ngx`: DLSS through NGX (`dlss.rs`). `1`: through Streamline (needs `sl.interposer.dll`). Else the title's FSR | once |
| `VICTORY_DLSS_MODE` | set, `performance` | the render scale the title is patched to (native, quality, balanced, performance, ultra) | once, at start (`upscale.rs`; `streamline::Asked`) |
| `VICTORY_DLSS_PRESET` | not set | model preset (E, J, K, L, M) | once |
| `VICTORY_DLSS_CNN` | not set | NGX path (`dlss.rs`) when `VICTORY_DLSS_PRESET` is unset: switches to CNN Preset E (`5`), A/B-toggleable in-run | every upscale (`toggled_off!`) |
| `VICTORY_DLSS_DIR`, `VICTORY_DLSS_SDK` | not set | where `nvngx_dlss.dll` and the SDK are | once |
| `VICTORY_FRAME_GEN` | set, 0 | DLSS-G on the NGX path (`fg.rs`); any value but 0 turns it on; needs `VICTORY_DLSS=ngx` | once |
| `VICTORY_FRAME_GEN_UI` | set, 1 | the interface scaled to the back buffer's size on the card and tagged (with either DLSS-G path) | once |
| `VICTORY_FRAME_GEN_FRAMES` | not set (1) | frames generated per rendered one, 1..5, at most the card's | once |
| `VICTORY_STREAMLINE_SDK` | not set | SDK folder for `fg.rs` | at run |
| `VICTORY_STREAMLINE_DIR` | set if `third_party/streamline/bin/x64/sl.interposer.dll` exists | the Streamline path's folder | once |
| `VICTORY_FRAMEGEN`, `VICTORY_FRAMEGEN_X` | not set | the Streamline path's frame generation, and frames shown per rendered (2..6; 0: ready but off) | once; `_X` live from the F1 menu |
| `VICTORY_XESS_FG`, `VICTORY_XESS_DIR` | XeSS 2x selection | Intel XeSS-FG and XeLL from SDK 3.0.2 on a native DXGI proxy, with standalone NGX SR or XeSS SR; mutually exclusive with both NVIDIA FG paths, Streamline and Reflex | once; restart to change provider |
| `VICTORY_XESS_SR` | independent SR provider | Intel XeSS SR, using SDK-supported input ranges and the selected render resolution; mutually exclusive with DLSS SR | once |
| `VICTORY_XESS_ADAPTIVE` | off | 2x FG starts after 12 base intervals at 40 FPS or higher; stops after four below 35 FPS or a gap of at least 250 ms; resets on failure/resize | once |
| `VICTORY_XESS_UI` | auto | auto uses verified HUD-less inputs; interpolate interpolates the full image without the HUD copy | once |
| `VICTORY_XESS_DEFER_TAG` | off | experimental until-next-present tagging only for private depth/motion snapshots retained through the present and a subsequent queue fence | once |
| `VICTORY_XESS_CALLSITE` | 1 | XeLL input-job identity uses three consecutive title return addresses instead of the OS worker thread; validated title-image bounds, thread fallback on failed unwind | once |
| `VICTORY_XESS_CORRELATION_TRACE` | off | bounded world-only input, submission, presentation and SDK-result diagnostics | once |
| `VICTORY_SLFG_CAMERA` | not set | experimental camera reprojection for Streamline DLSS-G using the title's verified camera window | once |
| `VICTORY_FRAMEGEN_HUDLESS` | not set | 0: no colour-without-interface copy (Series X) | once |
| `VICTORY_REFLEX` | not set | Streamline path: Reflex by itself (on, boost) | once |
| `VICTORY_STREAMLINE_PRESENT` | not set | the swap chain is Streamline's proxy even without frame generation | once |
| `VICTORY_DLSS_RR`, `VICTORY_RR_TARGETS` | not set | Ray Reconstruction plugin loads and reports (it does not draw); logs the textures around the upscale | once |
| `VICTORY_DLSS_JITTER`, `_MV`, `_REACTIVE`, `VICTORY_STREAMLINE_LOG` | not set | sign and scale fixes, reactive mask off, Streamline's own log | once |

`VICTORY_FRAME_GEN` and `VICTORY_FRAMEGEN` are two different paths with two Streamlines. They cannot be on together
(`fg::setup_problem` warns).

XeSS-FG is an independent, experimental 2x provider. A successful SR dispatch records private GPU-only depth/motion snapshots before restoring title resource states. The pool allows three reusable pairs (four with deferred tagging), bounded at 48 MiB logical bytes per pair; a 1280x720 pair is about 10.55 MiB. Sole-owner idle pairs are trimmed under memory pressure after ten seconds, and when the proxy is inactive. Allocation sizes and DXGI adapter usage are logged separately. Deferred tagging may avoid an extra SDK copy, but the SDK's internal traffic is not measured. Exact submitted frames, valid cameras and generation-bound XeLL markers are required; camera discontinuities, missing inputs and UI changes reset history. Missing inputs present the base frame without interpolation. FG SDK failure disables the proxy and falls back to native DXGI. The independent native SR backend serializes SDK calls on one executor, validates actual input sizes, and retains the feature until list retirement. A temporal recording/submission mismatch or SR execution failure stops the run instead of submitting potentially invalid output; select DLSS SR if this occurs. SDK runtime installation: `scripts/xess/fetch.ps1`; the DLLs are not tracked. Counters distinguish rendered presents and SDK-reported generated frames, not measured scanouts or input latency. Hardware smoke tests cover SR and both FG tagging modes; gameplay quality and performance require a live comparison.

The recording lease of a detached host list is released when its GPU flight lands, before the allocator burial lag. The presenter transfers its tag-list leases to the actual asynchronous flight, or releases them after a synchronous submission has completed. A submitted note and the deferred SDK session still independently retain the pair. The callsite capture on 2026-12-09 reported 53 busy refusals with three 45 MiB allocations. Deferred mode permits a fourth pair: the previous session lease, an earlier lease waiting on a later present-list fence, a queued frame and a new recording may coexist. The old executable's deferred 720p capture reported 168 busy refusals and three pairs totaling 33.75 MiB of driver-reported allocation (31.64 MiB logical). A fourth pair at that size adds 11.25 MiB of allocation (10.55 MiB logical); the 48 MiB logical per-pair bound stays unchanged. Non-deferred mode still uses three pairs. Neither the retirement change nor the fourth slot guarantees that arbitrary GPU lag can be absorbed without refusal; their effect on gameplay busy counts requires a comparable capture.

XeLL correlation captures on 2026-12-09 confirmed that the same input job migrates across eight OS workers. The thread-only reader rejected the same job after migration; the exact title-callsite identity preserves reader separation and the existing sleep/marker ordering. The quick-build follow-up reached 224/228 and 233/239 ready frames in late correlation windows and 97 SDK-generated frames for 114 rendered presents in its best batch, versus 6–16 generated per roughly 120 rendered previously. Missing or discontinuous camera/source history still causes legitimate bypasses; this is not continuous 2x or a measured display scanout rate. Reflex retains its existing thread-based identity.

Argument clamp:

| Name | Launcher | What it changes | Read |
|---|---|---|---|
| `VICTORY_INDIRECT_BATCH` | set, 2 | 0: one clamp per execution (or windows). 1: batches. 2: a dispatch does not end a batch until the title waits or draws. Unset reads as 1 | once (`draw.rs::batches`) |
| `VICTORY_INDIRECT_BATCH_FAST_RETURN` | not set (off) | Skips window bookkeeping after a successful batch has cleared the window; leaves recorded commands, scratch ownership and refresh unchanged | asked_for |
| `VICTORY_INDIRECT_PATH_CENSUS` | not set (off) | Counts host indirect recordings and maximum record counts by argument backing, including merged runs; not a GPU completion receipt | asked_for |
| `VICTORY_INDIRECT_WINDOW` | set, 1 | clamp a window of records a pass at a time | once (only the value 1) |
| `VICTORY_INDIRECT_MERGE` | not set | join adjacent one-record executions into one (with it off the counters run in `ab` builds only) | once |
| `VICTORY_INDIRECT_WIDE` | not set | on by default; 0 keeps 65,535 groups in x. Only an AMD card gets 2^20 | at pipeline make |
| `VICTORY_INDIRECT_REST` | not set | 1: a record that does not fit takes the rest of the budget | at pipeline make |
| `VICTORY_INDIRECT_ALL_FIT` | not set (off) | pre-sum a group's work with sticky saturation and skip the second lane-order walk only if its whole charge fits; original refusal order otherwise | once, at pipeline make |
| `VICTORY_INDIRECT_CARD_BUDGET` | not set | 0: the budget lives in mapped memory | once |
| `VICTORY_BARRIER_PRECISE` | not set | a clamp right after a clamp leaves its wait out | see `list::enhanced::precise` |
| `VICTORY_INDIRECT_TRACE` (+ `_FILTER`, `_FRAMES`, `_SAMPLES`, `_PER_FRAME`, `_RECORDS`) | not set | diagnostics: snapshots of arguments at consumption, armed by a file `go` in the folder | once |
| `VICTORY_MESH_STATS`, `_OPS` | not set | diagnostics: pipeline statistics of mesh calls, shares the trace's filters | once |

Ambient stand-in (all in the `ambient.rs` header; all off or neutral unless said):

| Name | Launcher | What it changes | Read |
|---|---|---|---|
| `VICTORY_AMBIENT` | set, 1.5 | share of the estimate for the diffuse light (0 or off: the title's own); `constant:<level>` | once |
| `VICTORY_AMBIENT_AIR` | set, 1.5 | bound of what the air scatters, a multiple of the light around | once |
| `VICTORY_AMBIENT_MARCH` | set, 1 | holds the marched in-scatter to that multiple of the room's mean | once |
| `VICTORY_AMBIENT_SETTLE` | set, 250 | the room's slow mean follows by the clock (ms) | once |
| `VICTORY_AMBIENT_SPECULAR` (+ `_NODEPTH`, `_ALPHA`, `_CAP`) | not set | estimate (or bound) for reflection rays that found nothing | once |
| `VICTORY_AMBIENT_ROOM`, `_PROBES`, `_ONCE`, `_V2` (+ `_V2_BOUNCE/FLOOR/BACK`) | not set | least light as a share of the mean; hold the transparency volume; one bounce only; brighter estimate for window-lit rooms | once |
| `VICTORY_AMBIENT_SPREAD` (12), `_TRUST` (1.5), `_BACK` (0.5), `_CUT` (1.6), `_MOST` (4), `_SHADE` | not set | tile smoothing, bound on the title's own light, back-facing share, cut detection, ceiling, crease shade | once |
| `VICTORY_AMBIENT_GATHER_HALF` | set, 0 | experimental: half the points a call, retaining camera-space rows without reprojection | `toggled_off!` (live in `ab`) |
| `VICTORY_AMBIENT_OVERLAP` | not set | the smoothing in the gather's stretch of card time | `toggled!` (live in `ab`) |

Ray tracing and memory by address:

| Name | Launcher | What it changes | Read |
|---|---|---|---|
| `VICTORY_BVH_BUILDER` | set, 0 | 1: the title's builder and traversal run; the ambient stand-in steps aside | once (`make::builder_asked`) |
| `VICTORY_RT_NATIVE` | not set | 1: asks for the builder too, and interposes the title's builder DLL (counts) | once |
| `VICTORY_RT_AUTO` | set, 1 | With `VICTORY_RT_HOST=1`: `1` also reads the walks of a program that `rt_sites.toml` does not list from its console code (`emit/sites/recognise.rs`) and makes them host ray queries; `only` reads every program so. All walks of a program or none: a refused one says `RT-HOST <hash>: translated with its walks: walk at ..: <why>`. A program a replacement is taken for is translated without it | once |
| `VICTORY_RT_PACK` | not set | which `rt` replacements are taken: unset or `1` all, `0` none, a comma list of hashes: those stay ours | once, with the replacements |
| `VICTORY_RT_HOST` | set, 1 | `1`: host structures and ray queries in place of the title's builds and walks, only where every known walk is covered (a build with the replacement pack, or `VICTORY_RT_AUTO` after a preload that translated every walking program it met; else off, one line says why: [rt-host-plan.md](../rt-host-plan.md), all or none). `probe`: interposes the builder DLL and asks the host's prebuild of what the title asks to be built (`rt_host.rs`); builds nothing. `build`: also records host bottom-level builds that nothing reads ([rt-host-plan.md](../rt-host-plan.md)) | once |
| `VICTORY_RT_HOST_BLAS_LEASE_BUILD` | not set (off) | With `VICTORY_RT_HOST_LEASE_FALLBACK`, admits new full BLAS builds for known undersized guest allocations. Compatible updates retain existing backing and capacity; unknown placement and new TLAS leases are excluded. | asked_for |
| `VICTORY_RT_UPDATE_BUILDS` | not set (on) | An update of a structure this layer does not hold is built in full from the same inputs, where a full build has room (the title's range, else a range of ours); updates go on from it. `0`: the update is refused and the structure stays missing. | `toggled!` (live in `ab`) |
| `VICTORY_BVH_QUARANTINE` | not set | the builder's stores stay out of title memory | once |
| `VICTORY_BVH_ONE_ARENA`, `_FAST_MEM`, `_SIZES_SYNC`, `_FAULTS_ALL` | set (1, 1, 1, 16384) only with the builder | one reserved arena with direct dirty uploads; read-only fast path for trace shaders; sync compaction bursts; fault page budget | `switch::on` at make; `SIZES_SYNC` is `toggled_off!` |
| `VICTORY_CARD_ROOM_FOR_ARENA` | set, 1 | the texture queue leaves room for the arena; has effect only with `BVH_ONE_ARENA` too | once |
| `VICTORY_MEMORY_ARENAS_AHEAD` | set, 1 | a worker makes arenas ahead (only matters with ray tracing; inferred from its doc) | once |
| `VICTORY_MEMORY_QUIET` | set, 1 | a call that names nothing new takes no lock | once |
| `VICTORY_MEMORY_FAULT_PAGES` | set, 40000 | budget of pages given a place from faults in a run | once |
| `VICTORY_MEMORY_DIRTY`, `_LEAN`, `_LAND_SENT`, `_ASK_RUNS`, `_BUFFER_FAULTS` | not set | off paths: dirty ranges, fewer kernel asks, landing at sends, runs asked once, buffers' faults | once |
| `VICTORY_REFLECT_FIX` | set, 1 | without the builder, the ray resolve and the ray activation still run (mirror showed the sky) | once |
| `VICTORY_RT_RESOLVE`, `VICTORY_ACTIVATE_RAYS` | not set | ask for the two ray passes without the fix; `ACTIVATE_RAYS=0` leaves activation out with the builder | once |
| `VICTORY_BVH_TRACE`, `VICTORY_RT_TRACE`, `VICTORY_MEMORY_DUMP` | not set | diagnostics: sizes asked, calls of the title's builder, dumps of arenas (a file `go`) | once |

## 7. Invariants and races

### Present

- **The copy comes before `Present` on the queue.** If `Present` goes first, the copy writes a buffer the compositor
  holds and the device is removed (0x887A002B). Streamline's proxy hid this by presenting on its own queue. Kept by
  `wait_idle` (not behind), or by the send thread's FIFO (behind).
- **Nothing asks for the back buffer while a `Present` is queued.** `wait_presented` before
  `GetCurrentBackBufferIndex`, `ResizeBuffers` and `drop_presenter`; the index is the one after that `Present`.
  `PRESENT_BEHIND` is off with frame generation, Streamline marks, or a frame read back at once (no slot).
- **The title is not let go earlier than before.** The line's count of presents in the air stays up until the queued
  call ran (`hold_present`, `release_present`), so `VICTORY_SUBMIT_FRAMES` still bounds the frames in flight. `Ran`'s
  `Drop` says so even when `Present` panics.
- **One composer slot per list in the air.** Descriptors are written at each present into the slot's own heap. A list
  is reused only when its flight is done (`flown <= FINISHED`).
- **A thin plane's state is read late.** `u32::MAX` means "the state its lists leave it in once translated"; read from
  `HostTexture.state` in the job.
- **Black or lost frames are not looked for in release.** The black-frame check and `popwatch` are diagnostics, and
  need the frame read back at once (no ahead slot).
- **The window must be ours to present to.** `title_window()` takes the title's own visible window of this process, or
  makes one.
- Known faults and runs: "The merge of the NVIDIA-RT fork turned DLSS off in the launcher" (findings.md;
  `VICTORY_DLSS=1` changed meaning); the 1/12 sections "The flicker is in every set measured with video",
  "VICTORY_PRESENT_HOLD" and "The cause of the flicker" (the present is a point where flights are settled unless the
  relay sends it ahead; `PRESENT_HOLD=1` over the four switches of run cmpB cut the added flicker from 105 in 4,914
  frames to 5 in 2,059; the cause found there is a landing, not the present: [06-landing.md](06-landing.md));
  `tried.md`: `FRAME_INTERVAL_MS=0` gives dark interiors.

### Upscaling and frame generation

- **A frame is named by one number.** Upscale tags, constants, plane tags and the present carry `presents + 1`. A
  frame whose upscale was not tagged (a menu, a video, a load) has generation off; the first tagged frame after such
  presents is a cut (`reset`).
- **DLSS-G is off for the present that resizes and the next two** (`cooldown = 3`).
- **The interface plane must be the back buffer's size** to be tagged; else it is interpolated with the scene (warning
  `E-GPU-FG-FRAME-GENERATION-PLANES-SIZE`). `VICTORY_FRAME_GEN_UI` makes a copy of the right size. SDR only.
- **HDR10 with a conversion or blend is not tagged.** The planes are not in the back buffer's colour space
  (`hdr_blend`); generation reads the composed frame.
- **Frame generation needs the window focused** (findings.md "DLSS Frame Generation through Streamline": "DLSS-G
  disabled: window not focused").
- **DLSS is recorded in direct lists only.** A title list that runs on the host compute queue
  (`VICTORY_ASYNC_COMPUTE`) is pinned to direct lists; the Streamline path then runs the title's own upscale for that
  frame.
- **Without the SDK nothing changes**: anything missing leaves the title's FSR and our plain present, with a warning.
- **Two Streamlines cannot share a device**: `VICTORY_FRAME_GEN` and `VICTORY_FRAMEGEN` are exclusive.

### Argument clamp

- **A batch or window must not outlive a write to its arguments.** Fixed in findings.md "Indirect batch invalidation
  and divergent-loop regressions": a batch kept across a counted or multi-record clamp after a dispatch wrote new
  arguments let a later dispatch run with the old record. Two hardware tests (batch/window/clamp selector, real
  `ExecuteIndirect`) and `synced()` at every clamp and draw. The D3D12 debug layer did not see it.
- **Clamps cut legitimate work beyond the bounds** (header "shortcut"): vertex counts of 2^23 and up, 2^26 instance
  vertices, 65,535 groups per dimension (x to 2^20 only on an AMD card), 2^20 groups per dispatch, the 2^27 budget. On
  an NVIDIA card the title's tile lists above 65,535 groups lose their tail (`indirect.rs::widest` doc: a 67,440-group
  list lost its last 1,905).
- **A tail slot of a window is garbage** (all ones). Charging it emptied every draw after it (run 93, 43 to 153 such
  records a frame). `bound_ahead` runs such a record empty and charges nothing.
- **`VICTORY_INDIRECT_MERGE` joins only what nothing could tell apart**: no title call between, same binding (epoch),
  same kind and pipeline, no count, one record, no pass of its own, records contiguous at the run's step. A joined
  execution reads what the run's first found (a documented shortcut).
- **The clamp replaces the list's compute root signature and pipeline**; the caller sets `host_pipeline = 0` and
  forgets roots.
- Not worth it, measured: `VICTORY_BATCH_PAST_WAITS` (-0.15 ms median, 18 of 30 pairs, inside the noise),
  `INDIRECT_BATCH_RUNS` (this title has no count executions), merging of `ExecuteIndirect` (`VICTORY_EI_MERGE`, never
  built: mean run 1.25, 76 % differ in pipeline or table). See findings.md "Fewer argument-clamp passes", "In-run
  A/Bs, uncapped" and "Measured and not worth it".

### Ambient stand-in

- **Only without the title's rays.** `on()` is false while `builder_runs()`.
- **No estimate before the first keep.** `KEPT`.
- **The program's image must be what the stand-in expects**: format (R9G9B9E5 as 32-bit, R11G11B10, or the volume's),
  the sizes (the miss program's image is half the picture's, its depth the whole), and dimension. Else "no stand-in
  for the indirect light: another image" is said once and the title's output stays.
- **A pass replaces the heap, root signature and pipeline of the list.** The state forgets them.
- Known faults, all in bug-journal.md: "Blocky shadows (...): squares of another brightness"; "Dark, murky canteen
  with white blotches on the floor"; "Backlit characters near-black, and the light taking seconds to build up after a
  camera cut"; "Why the air, not the geometry". And findings: `FRAME_INTERVAL_MS=0` and `LEVELS_ON_DEMAND=1` give dark
  interiors (tried.md "Unsound or refused"); a builder-on run lit less than the builder-off run (runs air15 and fg1;
  in Play-VIctory.cmd). docs/interior-light.md has the order to try the knobs in.
- Several paths here are "compiled, not run in the game" in the launcher's own comments: `AMBIENT_MARCH`,
  `AMBIENT_SETTLE`.

### Ray tracing

- **Host structures (`VICTORY_RT_HOST`), what a top level may name.** A prebuilt bottom level lies in a range of a slab
  (`rt/blocks.rs`, `Lease`), held by the top levels built while it stood and by the lists that built or bound them. Built
  again, it goes to a new range (`VICTORY_RT_REHYDRATE_ASIDE=0`: in place). Each build writes a stamp after it runs
  (`rt/marks.rs`); the instance pass compares it and gives an instance whose bottom level has none the structure that stood
  before (`Before`, 8 frames), else no structure: lists are translated side by side, so the table of bottom levels can name
  one whose build has not been sent.
- **Every build of a list that is sent is recorded, in the list's own turn.** Lists are translated side by side, so a later
  list's structure can stand in the map before an earlier list's build at the same address is reached. The map keeps the
  later one; the earlier is recorded all the same where it stands (`behind_takes`, `VICTORY_RT_BUILD_BEHIND=0` drops it).
  Dropped, the rays of the earlier frame trace a top level long past and the device is lost
  ([how it was found](../findings-rt60-2026-12-19.md)).
- **An update keeps the compacted size of the build** (`plain_update`, `VICTORY_RT_UPDATE_PLAIN`, NVIDIA): no query and no
  `ALLOW_COMPACTION`.
- **A bottom level's compaction copy is made also where its compacted size is not known** (`rt/calls.rs::copied`). The title
  frees the source two frames after it asks for the copy, so a refused copy loses the structure. Where the size is not the
  source's as the title's order has it (an update of it waits for its list's translation, or the card's answer has not
  landed), the copy goes into a range of ours of the source's size (`VICTORY_RT_HOST_LEASE_FALLBACK`). A source the title
  gave back since the call is refused, whatever stands at its address. Every other loss says `E-GPU-RT-STRUCTURE-LOST` (or
  `-NO-ROOM`) with its path
  ([structure loss](../findings-structure-loss-2026-12-24.md)).
- **Bit 29 of a slot's stride word says the view is a structure** (`STRUCTURE_WORD`). Replacement programs mask the kinds out
  of the stride: a new executable and a set compiled by the script of the same commit go together.
- **A walk whose structure is picked from the view heap** (`sites::View::Heap`) is traced through
  `ResourceDescriptorHeap[slot]`, the slot the title's code computes; `HostShader::heap_structures` makes the host keep what
  the slots show for each list that binds it (`rt/shown.rs`). A slot past the host's view heap is not traced.
- **The committed hit's data a query does not give** (`emit/sites/hostdata.rs`): the vertex positions come from the pool and
  the instance arrays (`u254`, `u244+k`), under the code's own triangle test, which becomes "this lane has a copy";
  ObjectToWorld3x4 from the committed getter; the header's frame word and the triangle's order word are constants of the
  format. The title's code then does the normal and the facing test itself.
- BLAS geometry-range reuse requires the exact native resource and address, sufficient capacity and a non-array BLAS range. `VICTORY_RT_COMPACT_PAYLOAD=1` (off) can limit compaction's auxiliary geometry copy/new allocation to the source generation's checked 16-byte-rounded logical payload, rather than older allocation capacity; TLAS arrays and unknown payloads retain the old extent. The source range cannot be shared indefinitely because later builds may overwrite it.
- **The builder is all or none.** A half-working builder wrote garbage bounds into title memory and crashed the title.
- **A record's decoded inputs, instance descriptions and build scratch are in kept buffers** (`rt/spare.rs`): the
  list's until its reset, then spare while asked for again within 10 s (128 MiB a pool), and let go by `victory-bury`.
  With the card from 80 % of its budget a pool keeps at most 4 scratches, or 16 inputs and 32 MiB; with the PC's memory
  short, none (`VICTORY_RT_SPARES_KEEP=0`: as before, the 4 largest scratches whatever the memory, 16 inputs and 32 MiB,
  released by the thread that reset the list). They are never cleared: a pass that reads one must have written every byte
  it reads in that same record, as they do today.
- **Structures and scratch stay on the card.** Only what the builder stores in title buffers of at most 256 KiB comes
  back. Title memory must not go over an arena's page: of a page the title wrote, only the dwords that changed since
  they were last taken go up. A packed structure goes up whole when the builder comes to it.
- **Stores are bounded.** A page of a title buffer takes the builder's stores only after one of its dispatches was
  given that buffer as a UAV.
- **A page not there is a lost access**, and a fault only helps the next frame. Permanently blackholing pages after
  three refusals broke unstreamed pages (pitch-black walls, run rt-p2b; bug-journal.md "Pitch-black interior walls and
  missing frosted glass").
- **Compacted sizes must be real before the title reads them.** `BVH_SIZES_SYNC` syncs bursts only; steady state must
  stay skipped (+144 ms p90 spikes when it synced; run rt-ab). Open: a later burst can overlap when the title's
  streaming thread reads a size slot before `list_reset`.
- **The card's memory.** The arena chunks are never let go (13 to 20 chunks, 0.8 to 1.3 GB) and are made with no room
  test; the texture queue keeps room free for them (`arena_room_kept`); else card copies of title buffers were turned
  down and a pass went 0.16 ms to 22 to 39 ms (findings.md "The held budget turned buffer copies down; the arena's
  room is kept instead").
- With the builder off the memory switches cost the frame 7 ms (bis-bvhoff 40.0 against 47.0): they are set only with
  the builder.

## 8. How to look at it

Log lines (grep these words; most need `VICTORY_LOG=info` or an `VICTORY_LOG=warn,victory_gpu::frames=info`):

- Present: `presenting to a window`, `the swap chain's buffers were made again for another size or format`, `display
  output: compositing two planes` / `converting one plane to HDR10`, `presents called by the send thread
  (VICTORY_PRESENT_BEHIND=1)` (how often and how long the line waited for the last one), `frame presented (since the
  last line` (at power-of-two frames), `submissions prepared by a thread of ours, per frame (VICTORY_ASYNC_SUBMIT)`
  (the line's thread, with ms "at presents").
- Frame rate: `fps, ... ms/frame (release)` and `frame times, ms:` (target `victory_gpu::frames`, release build, only
  with `VICTORY_FRAME_TIMES=1`; every five seconds, the rate over the last second or more). `VICTORY_TIMER_LOG=1` for
  the clock's bands. F3 or `VICTORY_PANEL=1` shows the numbers on the picture.
- NGX path: `FidelityFX: the title's first upscaling, done by DLSS`, `DLSS: the first upscaling recorded, host
  textures`, `FidelityFX upscaling by DLSS not done` (warn), `FidelityFX: 256 upscalings and no jitter yet`.
- Frame generation (fg.rs): `frame generation: ... frames shown a second for ... rendered`, `frame generation: mode
  set`, `frame generation: constants sent to Streamline`, `frame generation: Streamline started, DLSS-G supported`,
  `presents and no upscale of the title reached it` (warn at 300 presents), `DLSS-G reports a problem` (status bits: 1
  resolution too low, 2 Reflex not seen, 4 HDR format, 8 constants invalid, 16 no GetCurrentBackBufferIndex).
- Streamline path: `DLSS per frame:`, `DLSS Frame Generation:`, `DLSS Frame Generation, time per frame:`, `Reflex
  state:` (every ten seconds). `VICTORY_STREAMLINE_LOG=<folder>` for Streamline's own log. `victory upscaler-check`
  (`streamline::check`) tests the hand-over and the teardown.
- Indirect: `indirect executions per frame:` (joinable runs and why the others are not; `ab` builds, or with the
  joining on), `indirect mesh dispatches:
  the largest group count asked for` (and the records that ran empty for want of budget), `no argument clamp: indirect
  execution dropped` (warn), `indirect draw dropped: pipeline does not match the command`.
- Ambient: `a stand-in for the indirect light` (first five times), `no stand-in for the indirect light: ...` (warn,
  once per reason), `a stand-in for reflections (VICTORY_AMBIENT_SPECULAR=${share},${sky})` (every ten seconds),
  `reflections stand-in status (not an error)` (once per outcome, info), `stand-in status (not an error)`
  (probes, info). Expected outcomes and successful passes stay at info; rejected resources and failed passes
  keep their own warnings. No-depth and bounded outcomes are separate counters, not a subset of one another.
- Ray tracing: `title memory by address:` (every ten seconds: pages, arenas, faults, ms), `submission synced for BVH
  compacted sizes`, `the ray-tracing structure builder rests`.

Probes and tools:

- `VICTORY_AB=<seconds>,<switch>...`: in-run A/B of `toggled!` switches (the clock-based ones are not part of it;
  `VICTORY_LIGHT_LOCKS` is not). Compare with the switch off in the same executable
  ([../measuring.md](../measuring.md)).
- `VICTORY_GPU_TIMING_LISTS=1` (diagnostics): the card's clock around each ambient pass
  (`card_split::PassSite::Ambient*`).
- The present-hold and dip probes (the card has run everything at each present; what each list drew as the card counted) are a patch outside the tree (part 10, section 5.6).
  `VICTORY_INDIRECT_TRACE=<dir>` with a file
  `go`.
- `victory replay` ([../replay.md](../replay.md)): a frame recorded with `VICTORY_RECORD_*` runs again with the clamps
  as the game ran them; `--skip-clamps` (no clamps, arguments kept from a first run), `--batch-clamps` /
  `--batch-clamps 2` (as `INDIRECT_BATCH=1` / `2`). Our passes recorded into the title's lists (the ambient passes)
  are part of the frame a recorder takes (inferred; the clamp's pipeline is named for the replayer in
  `replay/play.rs`). The recorder is refused on this PC for lack of memory (tried.md "Not possible on this PC").
- `VICTORY_MEMORY_DUMP=<folder>` (+ file `go`): dumps the arenas. `VICTORY_BVH_TRACE=1`, `VICTORY_RT_TRACE=1`.
- Unit and hardware tests, by `#[test]` counts in this tree (not run for this file): `frame.rs` 4, `frames.rs` 3,
  `fg.rs` 9 (projection, tag ring, the switches that starve generation), `fg_sl.rs` 3, `dlss.rs` 3, `hdr.rs` 3,
  `compose.rs` 5 (on the card), `streamline/plan.rs` 8, `streamline/reflex.rs` 20, `streamline/targets.rs` 4,
  `ambient.rs` 17 (settings and passes on the card), `indirect.rs` 27 (hardware, with the debug layer),
  `indirect/merge.rs` 11, `indirect/trace.rs` 11, `indirect/stats*` 12, `draw/batch_tests.rs` 3, `memory.rs` 19
  (including the unified arena on the card), `host/send_thread.rs` 4, `queue/behind.rs` 12, `queue.rs` 5,
  `host/panel.rs` 6, `host/menu.rs` 6. `streamline.rs` itself has none (its parts do). The BVH ray test is checked bit
  for bit against `crates/victory-shader/src/bvh.rs` on the card (`emit::intersect_tests`).

## 9. Costs

All on the RTX 4070 SUPER box. A run name is the one findings.md gives.

| What | Number | Run / source |
|---|---|---|
| Present behind (`PRESENT_BEHIND`) | -0.53 +-0.15 ms mean (19 pairs, EARLY_SIGNAL on); -0.14 ms with p95 +2.0 (35 pairs); -0.19 ms with p95 +2.2 | es3; ag1; fk1 (findings.md "FPS on the evening of 29/11"); tried.md calls it "mixed in others" |
| The title's FSR instead of DLSS (NGX) | some 7 ms of the frame slower; also a 21 MB buffer the FSR passes write went to the card and back each frame | Play-VIctory.cmd comment; findings.md "The merge of the NVIDIA-RT fork turned DLSS off in the launcher" |
| Frame generation (fg.rs, off in the launcher) | 42.8 frames shown for 21.5 rendered; 2.00 shown per rendered with the UI copy | fg1-1127-1703, fg2-1127-1710. Rendered p50 35.0 ms against 30.9 ms of main in the one run of the Streamline path (+4 ms, not explained, one run, a build beside it) |
| Frame generation's card memory | textures stop at 80 % of the budget (10.5 GB of 11.1 in use) | Play-VIctory.cmd comment, fg1 |
| One argument-clamp pass | about 20 us | field-notes.md; findings.md "Fewer argument-clamp passes" |
| Clamps in a gameplay frame | 4,809 indirect executions (3,523 mesh draws, 948 dispatches, 338 draws); 2,355 clamps with windows; ~130 batch passes with `BATCH=2` | draw.rs docs; findings.md |
| Replayed frame, clamps | 84.6 ms; 75.3 ms with the clamps in 133 passes; 77.7 ms in 980 (the doc does not say which form the 980 is) | draw.rs `batches` doc (replay runs) |
| A shadow draw with a window-clamped record | 14 to 16 us, 4,126 records a frame before windows | run 79 (draw.rs `windows` doc) |
| `BATCH_PAST_WAITS` | -0.15 ms median (130 to 94.5 passes), noise | clampab2 (off) |
| The title's own indirect work, card | 11.2 ms of a 21.6 ms busy frame (the title's, not our clamp) | gt-base (field-notes.md) |
| Ambient stand-in | not measured by pass in findings.md. In the one comparison: same 33 ms p50 at 1.5 as at 0.8; RT off with the stand-in p50 33.4 ms against 85.8 ms with the builder (before the memory switches) | amb-a15 against lt-play (field-notes.md); rt-off2, rt-base |
| Ray tracing builder, with its memory switches | RT card cost ~48-50 ms -> ~4.2 ms; total card 27.7 to 28.4 ms; release p50 55.7 ms under memory pressure; `GetWriteWatch` 10.5 -> 4.1-4.8 ms | rt-base, rt-p3, rt-p4, rt-rel (findings.md "Making the title's ray tracing fast on NVIDIA RTX") |
| Builder memory switches with the builder off | +7 ms | bis-bvhoff 40.0 against 47.0 (Play-VIctory.cmd) |
| Clock, HDR conversion, panel, menu, Reflex | not measured | |
| Merging indirect executions | not measured (a counter only) | |

## Surprising points found while reading

- `dlss.rs` header says the NGX path is `VICTORY_DLSS=1`; the code is `ngx` and `1` is Streamline (`dlss::ngx_asked`).
- `VICTORY_CARD_ROOM_FOR_ARENA=1` is set in the launcher but does nothing while the builder (and `BVH_ONE_ARENA`) is
  off.
- `AMBIENT_GATHER_HALF` is now off in code and the launcher: its retained rows are not reprojected and the
  points buffer is shared by two roles. `AMBIENT_OVERLAP` remains on by default. A live lighting comparison
  is still required; see the v11 long-session findings.
- `fg::present_end` sleeps for Reflex with the `Control` lock held, on the thread that presented (inferred:
  `victory-submit` when the line is on). No other thread waits for it: `fg::resizing`, `present_start` and
  `present_end` are its only takers, all called from `present_planes_with` under the `Host.presenter` mutex, and
  the only other taker of that mutex is `drop_presenter` (`victory upscaler-check`).
- On a card that is not AMD the title's tile lists above 65,535 groups lose their tail (`indirect.rs::widest`).

## Long-session recovery (2026-12-07)

Streamline result 39 is a budget warning after a recorded evaluation, not a
failed recording. `streamline.rs::record` now recognizes it as success and
leaves the SDK warning intact. A shared indirect-budget allocation failure is
remembered for one list recording; `host/budget_retry.rs` allows another try
after reset, while retaining a successful allocation for the list's lifetime.
Neither correction changes the ordering of submissions or resolves the FG
out-of-order and mutex warnings.

The follow-up preserves assigned pending presents in the bounded Reflex
frame table ahead of abandoned unassigned simulations. The regression case
otherwise loses an older association and presents a newer index first.
This is a local ordering defect, not proof of the cause of the historical
SDK skips. `VICTORY_FG_PRESENT_TRACE=1` (off, read once) annotates the two
skip messages with latest marker and host Present observations; it does not
identify the SDK's internal frame, add locks, or change pacing.

### 2026-12-14: RT + DLSS-G device hang follow-up

The latest local session recorded 14 out-of-order SDK skips, a worst frame of 146.1 ms (paging), and
1.4–2.4 GiB of free physical RAM in critical windows. The GPU reported DEVICE_HUNG before the Streamline
failure cascade; the Windows driver event reported an MMU fault. There is no identified faulting GPU address
or command. Eight RT compaction placement warnings are a separate lead, not proof of the crash's cause.
The relay now records a bounded ordered sample of outstanding flights and pipelines on its fatal fence paths.
The submission/token/HUDless changes above are correctness fixes; live RT + FG validation remains outstanding.
The private snapshot and HUDless recording lease changes address the pre-present content and repeated-list
ownership defects in code; their SDK receipts, refusal rate, memory cost and visual result still need live
qualification. The RT descriptor ownership transition must also be audited at the actual host overwrite,
rather than removing an older owner merely because a guest descriptor changed.

Reflex 2 Frame Warp: NVIDIA's announcement states the public SDK is forthcoming and Frame Warp is
currently incompatible with DLSS Frame Generation. The installed Streamline 2.14.16 SDK has no
Latewarp header or plugin. The independent native NGX feature-15 probe qualified the signed NVIDIA
310.7.0 runtime on RTX 4070 SUPER / driver 621.24: 1280x720 synthetic RGBA8 and R32F inputs,
ordinary depth, direct-queue completion, zero differing RGB pixels for passthrough and identity,
858763/921600 differing pixels for rotation, zero untouched output pixels. This establishes
feature execution, not the geometry of the warped picture, latency, or FG compatibility.
The second native probe used 2560x1440 RGBA8 and reversed Z. Half-size 1280x720 R32F
and R32G8X24_TYPELESS (a D32S8 depth/stencil resource) produced zero RGB differences
against full-size R32F with constant depth and the same yaw, zero untouched pixels
and no debug-layer errors. Unequal depth extents work for these synthetic inputs;
general scene fidelity has not been established.

`dlss::latewarp` is the reusable native backend (parameter contract from the MIT-licensed
[reflex2-warp-lab](https://github.com/chasmlol/reflex2-warp-lab), independent Rust implementation).
Its explicit preparation must occur before the first native NGX initialization: the existing
SR directory remains first, the authenticated runtime directory is appended and its exact
file is pinned against replacement. SR capability discovery is separate from the shared
NGX startup; Latewarp never initializes or shuts down another context. The backend checks
feature requirements on the host adapter LUID and the loaded module path via a balanced
full-path module reference. A fresh verbose NGX log must also report the secure-load
selection of the same qualified path and version before and after creation (NGX can
consider OTA caches); a missing or unexpected receipt refuses admission. The existing
VIctory ProjectID rather than the standalone probe's sample application ID still needs
device qualification.
No DLL, private SDK, or runtime path is embedded in the tree.

The backend records into an open native direct list with full-size RGBA8 HUDless/output,
full-size R32F depth or reversed-Z half-size R32F/R32G8X24_TYPELESS depth, distinct backing,
actual subrect extents, four finite row-vector camera matrices and explicit depth direction;
the inputs remain in non-pixel shader resource state,
output in UAV. An idle feature moves into its recording together with the input/output
COM owners and matrices; only completion of every execution or permanent discard of an
unsubmitted list may retire it. At retirement the NGX matrix and resource pointers are
cleared while their owners are still alive. A lost recording is quarantined and subsequent recording
refused. The caller restores bindings, certifies the rendered and latest camera identities
and states, and must not resubmit an already retired recording. Other depth extent
relations, HDR formats and UI masks need independent qualification before admission is expanded.
No extra transfer or wait is introduced by the backend. Native Reflex scheduling/markers,
late pose production and final UI composition still require proof; direct NGX feature
execution alone is not full Reflex 2. There is no production Present caller or launcher
toggle; FG/Streamline sessions are refused.

The diagnostics-only ignored Rust device test
`dlss::sdk::latewarp::smoke::latewarp_d3d12_smoke` uses the actual host device and
shared NGX context. In a fresh process with `VICTORY_LATEWARP_TEST_DIR` set to the
qualified local DLL directory, `VICTORY_D3D12_DEBUG=1`, and all FG/Streamline/Reflex,
software WARP and asynchronous residency options off, run only this test:
`cargo test -p victory-gpu --locked --features diagnostics --lib dlss::sdk::latewarp::smoke::latewarp_d3d12_smoke -- --ignored --exact --nocapture --test-threads=1`.
It requires shared SR capability, exact identity/rotation/identity-again RGB readbacks,
fresh output sentinels, physical fence receipts and a clean D3D12 error queue.
This is not yet a recorded Rust-backend hardware result.

With `VICTORY_RESIDENCY_PRIORITY=1` (default off), newly created committed
HUDless FG copies receive a HIGH WDDM residency hint. SDK-owned allocations
and synthetic check textures are not tagged by this path. This changes no
copy, fence, or tag lifetime and does not guarantee that a resource stays
resident.

The native RT path now refuses updates with an incompatible host geometry
layout, stale source generation, different backing/address or insufficient
ticket extent. This is not proof of unchanged index contents or guest
allocation ownership. Overlapping same-batch AS destinations are ordered
with a UAV barrier; no new cross-queue assumption is made.

The title updates in place (the source is the destination) and does not learn of a refusal. So an update with
nothing standing at its destination is turned into a full build at the call (`rt/calls.rs::built`), before it is
placed: it is never a larger build inside a compacted range ([clean log](../findings-clean-log-2026-12-24.md)).

The cached table of bottom levels (`rt/structures.rs` `LIVE`) is retired by the
1 s sweep when a bottom level changed since it was made and no top-level build
asked for it for 600 frames; the next build makes it anew. Lists and top levels
hold their own reference. `VICTORY_RT_TRIM_STALE_LIVE=0` keeps the table.
