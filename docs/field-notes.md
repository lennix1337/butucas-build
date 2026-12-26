# Field notes (what this project has learned)

Facts below were measured on this PC (RTX 4070 SUPER, Ryzen 9800X3D, 16 logical CPUs) in late November 2026. Run names are capture folders under `<data dir>\profile\`. Older numbers in `docs/findings.md` from the RX 7900 XTX and i9-12900K era do not transfer. A bullet marked "uncertain" was not proven. A switch described as "compiled only" was never run in the game and must not be reported as a win. A switch marked "not in the tree" has no reader in `crates/`, `apps/`, `scripts/` or `docs/` of the main checkout (it may live in an unmerged worktree). Check with `git branch --contains` before relying on it.

## Where the frame goes now

- The frame is a chain of threads waiting on each other. `victory-submit` works 31 to 33 ms of a 33 ms frame, and past 33 ms the title waits at the present (findings "The submitting thread").
- Submit thread slices (fg1-1127-1703 and sweep1-1127-1856, ms per frame, overlapping): list steps 12 to 15.5 (refreshes about 8), copies into card memory 5.3 to 6.5, write-watch asking 4.4 to 5.4, title bytes under in-flight writes 3.9 to 4.5, card-step planning 3.3 to 3.8, waiting for flights 2 to 3.2.
- About 92 % of refreshes copy nothing (about 10,000 a frame, about 9,200 empty). Making the "is it clean" test cheaper did not move the frame: memo-ab2 cut the helper threads' questions from 9 ms to 0.5 ms and the frame stayed 39.9 against 40.4 ms. The wall is the roughly 990 refreshes that copy (45 to 57 MB, longest job 4.6 to 7.5 ms) plus lock and guard waits.
- GPU time is also high. In gt-base the card was busy 21.6 ms of a 33 ms frame, with indirect work 11.2 ms, dispatches 6.8 ms and decal defrag 5.7 to 11.9 ms. Cutting the CPU to nothing would still leave about 25 ms. Real 60 fps needs both sides roughly halved.
- Asking the write watch is mostly kernel plus a TLB flush on every core the process uses (`watch.rs`, around line 612 in the draft; re-find it, the file changed). Moving it to another thread does not remove it.
- The "copy-back" thread runs beside the frame. The 10.7 to 12 ms in the frame line is the landing thread's own time and is not the critical path.
- PCIe receive was about 216 MB a frame (about 6 GB/s at 29 fps). Our sends are about 35 MB of it. About 180 MB a frame is not attributed to any kind in the logs. A `VICTORY_BUS_CENSUS=1` counter was written to count where bytes live, but it is not in the main tree and has no result. Texture streaming is not the cause ("uploaded since start" barely moved).
- A frame has about 36,000 list calls (45 to 67k in a chase) and about 400,000 descriptor slots looked at, of which about 40,000 are mirrored. Cost is per-call and per-slot bookkeeping.
- The shader translator makes 2.43 times the console's instruction count (4.65 M to 11.28 M DXIL). Wave64 handling is under 1 % of DXIL. The sum of shader savings was estimated at 0.2 to 0.6 ms, so shader micro-work waits behind the CPU side.

## The threads of the layer

- The frame's critical chain is `victory-submit`, `victory-wide-*`, `victory-list-*`, `victory-send`, `victory-relay` with `victory-late-wait` and the land pool, `victory-heap-sync`, and `victory-aside`. The rest are off the frame path.
- `victory-submit` (`queue/behind.rs`) exists only with the thin path or `VICTORY_ASYNC_SUBMIT=1`. Without it the title's own thread runs the submission inline. The launcher sets `VICTORY_THIN=1` by default.
- `victory-list-*` (`VICTORY_THIN_THREADS`, default 8, clamped 1 to 32, `list/thin.rs:317`) translate recorded list calls. Doing it on the title's five recording threads cost 160 to 190 ms of CPU a frame.
- `victory-lists-ahead` keeps 16 to 32 idle host lists ready. Never create D3D12 lists on the submit thread (about 7 % of it, run prof3).
- `victory-wide-*` spread host-copy refreshes. The submit thread is one of the workers and a flush waits for the slowest piece.
- `victory-send` does the queue call, fence signal and timeline stamp (`host/send_thread.rs`). It must always signal each job's fence value, even on error or panic. It must never take the queue-order, submission or line locks, because the submit thread waits for it while holding the queue-order lock.
- `victory-relay` lands flights in line order without the submission lock. A failed spawn is fatal. Anything that must observe finished work calls `drain` or `settle`.
- `victory-bury` only drops retired objects, held `bury_lag()` submissions (`host.rs:582`; default 64 per the draft, not re-checked). Releasing card and PC memory inline on the landing thread held up the next landing (24 ms a frame, run tl3). Send big releases to that channel.
- `victory-card-awake` (`host/awake.rs`) keeps the card clocked up and stops after 0.25 s without submissions. Without it a frame whose lists take 30 ms takes 38 to 40 ms in replay.
- Pipeline creation and shader translation never run on a title thread. A first world frame needing over 1,200 pipelines on recording threads ran past the title's 30 s watchdog and ended a run.
- Helper priority is capped at the submitter's last reported priority. Do not raise a helper above it.
- The title's own threads have hard core masks and tiny job pools. The 13 pool workers were about 4 % busy (0.57 core), so a bigger title pool or a different processor-info answer does nothing.
- Placement experiments: `VICTORY_SUBMIT_CORE`/`RELAY_CORE` are not in the main tree and are unmeasured (core1 looked worse but the run was contaminated). `VICTORY_CORE_SPLIT` (in the tree, read once at load) keeps the last core for victory-submit and victory-send with CPU sets, like the console's system core. In separate runs at AT=150 it left p50 alone and made p95 worse: cs0 30.0/39.1, cs1 29.9/42.2, cs2 30.2/41.6 ms (cs*-1128-07xx). It stays off.

## Code map

- Map before reading: the large files (`host.rs`, `descriptor/host.rs`, `shadow.rs`, `draw.rs`, `watch.rs`, `resource.rs`, `rt.rs`) and `victory-shader`'s `emit/lower.rs` and `resource.rs` have all been split into child modules by responsibility; see the module maps below and use `ripwire` first.
- Translator module map (`crates/victory-shader/src`). `emit/lower.rs` keeps the types (`Lowered`, `Parts`, `Fixed`, `Lower`), `lower()` and the re-exports; its children in `emit/lower/` hold the rest, each with a `//!` head. Methods of `Lower` are spread over `impl` blocks in the children, so look a method up by family: `driver.rs` (construction, `run`, the per-instruction dispatch `inst`), `flow.rs` (loops, exits, edges, phi filling), `operands.rs` (reading values, register writes), `alu_helpers.rs` (small float/bit helpers), `scalar.rs` (`sop`, masks held as numbers), `valu.rs` / `valu_int.rs` / `valu16.rs` / `valu64.rs` (vector ALU by width), `memory.rs` (title memory, smem, constants), `buffer.rs` (typed and raw buffers, format loads), `image.rs`, `descriptors.rs` (handles, samplers, heap indices), `inputs.rs` (stage inputs, user data, interpolation, vertex fetch), `outputs.rs` (exports, mesh indices), `exchange.rs` (lane and wave exchanges, quad and first-lane reads), `lds_ops.rs` (`ds`), `masks.rs` (lane-mask analysis), `signature.rs` (packed interpolant layout), `switches.rs` (environment switches, thread-local settings, host settings; re-exported by `lower`), plus the older `lanes`, `lds`, `marks`, `perm`, `rewrites`, `trail`, ... Tests: `lower/tests.rs`, `lower/fixed_tests.rs`. `emit/mod.rs` keeps the driver and switches; its unit tests are `emit/emit_tests.rs`, `emit/atomic_tests.rs`, `emit/barycentric_tests.rs`. `resource.rs` keeps the types and `track`; `Tracer`'s methods are in `resource/terms.rs` (copy propagation, sums), `addresses.rs`, `classify.rs` (descriptor classification), `waterfall.rs`, `spills.rs`; tests stay inline in `resource.rs`. A moved method that other files call is `pub(super)`: it is a private method of the family, not an API. `victory-shader/build_sources.rs` certifies test-only files by module name, and `tests` is taken by `lower/tests.rs`: a new extracted test module needs a name declared once in the crate (hence `emit_tests`). Any byte moved under `victory-shader/src` changes the translation fingerprint once.
- `shadow.rs`: host copies of title buffers, refreshed from title memory before a submission. Only ranges that draws are known to read are refreshed.
- `watch.rs` and `watch/` (split by responsibility, see the module map below): title write tracking. Write watch for ordinary reservations, read-only guards with a vectored fault handler for physical-page views in 64 KiB blocks. A block is clean only while every view of its page is read-only.
- `descriptor/host.rs`: host descriptor heaps mirrored at the title's slot positions.
- Module map of the four large files, split by responsibility in 2026-12 (a pure move: no body changed; each child file's head says what it holds, which thread runs it and what it must not do). An agent told "work on X" reads the one file of X:
  - `draw.rs` (state of a list and its setters) with `draw/`: `tables.rs` (table plans, `State::tables`), `bind.rs` (`prepare`, `bind`, root words, samplers), `marks.rs` (marks and memory readiness), `calls.rs` (`draw`, `draw_indexed`, rectangles, UI meshes), `interface.rs` (placing the interface in the picture), `dispatch.rs` (dispatch, mesh dispatch, `ambient`), `indirect.rs` (indirect arguments, windows, batches, command signatures), `bake.rs` (early texture and bake passes), `heap_textures.rs` (the heap pass, texture side), `heap_buffers.rs` (the heap pass, buffer side, warm pass), `ready.rs` (ready caches, `readable`), `describe.rs` (diagnostic text); the older `native*.rs`, `dedupe.rs`, `decal_capture.rs`, `heap_sweep.rs` and the `*_tests.rs` stay.
  - `descriptor/host.rs` (`HostHeap` and how it is made) with `descriptor/host/`: `slots.rs` (slot words, dynamic slots, free-slot sweep), `mirror.rs` (`mirror`, `mirror_inner`), `listed.rs` (views a list wrote down), `flip.rs` (late showing, requeue, pending list flips), `spans.rs` (address spans, written pages, GPU ranges), `queue.rs` (the texture queue and its lock), `texture_slots.rs`, `view_words.rs`, `desc.rs`, `buffers.rs`, `keep.rs`, `nulls.rs`, `make_views.rs`, `kept.rs`, `tests.rs`.
  - `resource.rs` (descriptions, `Heap`, `Resource`, `HostTexture` types, interface tables) with `resource/`: `layout.rs`, `formats.rs`, `twins.rs`, `footprints.rs`, `memory.rs`, `hosted.rs`, `room.rs`, `census.rs`, `host_texture.rs`, `create.rs`, `placed.rs`, `ended.rs` (records of ended resources), `tests.rs`.
  - `rt.rs` (head, publication hooks) with `rt/`: `pool.rs`, `counters.rs`, `structures.rs`, `blocks.rs`, `shown.rs`, `calls.rs`, `describe.rs`, `record.rs`, `passes.rs`, `census.rs`, `marks.rs` (which bottom levels the card has built). `aftermath.rs` (built with the feature of that name): the card driver's record of a lost device, and beside it the last ray tracing builds, traces and lists sent.
  - Rules the split follows: a moved item used by a sibling is `pub(super)`; the parent re-exports each child with a glob, so `crate::draw::X`, `crate::descriptor::host::X`, `crate::resource::X` and `crate::rt::X` paths are as before; a `static` is still one static, in the file of its users.
- `host/card_steps.rs`: reads of title memory that in-flight shaders may still write run on the card in flight order. `cut_for` is where a refused card copy turns into a wait.
- `host/send.rs` freezes each submission's bytes when prepared. `land.rs` and `host/relay.rs` `relay_land` copy shader writes back in one merging pass.
- `inplace.rs` opens a host heap on title memory. `memory.rs` handles raw 40-bit addresses for RT through arenas of ours with a copy on the card.
- `pipeline/make.rs` has workers and a per-title-frame wait budget. Past it, a draw whose pipeline is not ready is dropped. `pipeline/library.rs` is keyed by the full host description and refuses a library from another adapter or driver. `pipeline/known.rs` is the book of every pipeline the title created (about 84,000 while loading, about 2,000 drawn).
- `shader_cache.rs` keys translations by container and by a hash of the translator's own sources. A switch that changes emitted DXIL must change the key. `VICTORY_SHADER_HOT` was first wired only into an uncalled function and had to be fixed (commit `6995961`); it is not in the working tree now. Adding a field to `HostShader` means adding it to `encode` and `decode` as well.
- `ambient.rs` is the pattern for GPU work recorded into the title's list. `fg.rs` and `streamline.rs` (with `streamline/abi.rs` and `streamline/runtime.rs`) are frame generation, `dlss.rs` the NGX path. `frame.rs` is the software frame clock.
- Three macros in `switch.rs` read a switch once: `toggled!` (on unless `0`), `toggled_off!` and `asked_for!` (off unless exactly `1`). They flip with `VICTORY_AB` only in diagnostics builds. In release they collapse to a `OnceLock`.
- A claim that the off path is identical needs checking. Past misses: an empty log field changed warn lines, `Instant::now()` ran on every call, a mutex was taken before the switch check, and kernel wrappers dereferenced title pointers before checking the switch. Check the switch first, before touching title pointers.
- The launcher defaults live in `apps/victory/play-defaults.txt` (loaded by `Play-VIctory.cmd:66` and baked into `victory play`) as well as launcher-specific files (`Play-VIctory.cmd`, `apps/victory/src/play.rs` `SETTINGS`, `crates/victory-policy/src/lib.rs`, `scripts/play-foxhound.ps1`, `scripts/play.ps1`, `play-nvidia.ps1`). Check all of them when changing a default.

## Module map of `host.rs`

`host.rs` (about 750 lines) keeps the `Host` struct, how the device is made (`create`, adapters, `queue_wait`) and the list of children; it re-exports what the children define, so `crate::host::x` paths did not change. The split was a pure move: no body changed, private items became `pub(super)`. Children that existed before (`send_thread`, `card_steps`, `refresh`, `prep`, ...) are in the frame table of AGENTS.md. New ones, by stage of the frame:

| Stage | Child | What lives there |
|---|---|---|
| 2 | `lists.rs` | `HostList`, preludes and allocators, `new_list*`, close, reset, `prelude` |
| 2 | `texture_states.rs` | legal states, barriers, twin and plane copies |
| 2, 4 | `deferred_work.rs` | what a list defers to the submission and `run_deferred` |
| 2 | `list_scratch.rs`, `list_keep.rs`, `diag_notes.rs`, `list_timing.rs` | scratch and upload space of a list, what it keeps alive, debug notes, timestamps |
| 4 | `submit.rs` | `execute*`, `send_late`, `submit_cut` |
| 4 | `joins.rs`, `blocked.rs` | joining submissions, what a late list may not run past |
| 4, 5 | `card_work.rs`, `card_before.rs`, `card_clock.rs` | compare passes, plans and steps, the card's work before the lists, the card clock |
| 5 | `memory_pools.rs`, `copy_mapped.rs` | pools of upload/read-back/scratch buffers, copies of title bytes (fault-safe readers) |
| 6 | `line.rs`, `late_switches.rs`, `early_signals.rs` | the line of flights, its switches, early signals and whether a wait is met |
| 6 | `settle.rs`, `late_helper.rs`, `relay.rs` | settling flights, the late and relay threads, the landing (`relay_land`, `relay_card_back`) |
| 7 | `meter_window.rs`, `device.rs` | window, presenter and meter; device features, view heaps, video memory |
| 7 | `pace_thread.rs` | the frame pacer's thread, queue and pictures (`VICTORY_FRAME_PACER`; its controller is `../pacer.rs`) |
| any | `retire_queue.rs`, `keep_policy.rs` | retirement of host objects, how long freed memory is kept |
| any | `probes.rs`, `counters.rs`, `flight_trail.rs`, `removal_log.rs`, `split_stats.rs` | clocks, counters, the trail and the device-removal log, the split of a submission's time |

## Module map of `shadow.rs`

`shadow.rs` (about 600 lines) keeps the `Shadow` and `Card` structs and the small accessors of `Shadow`; the children are re-exported from it, so `crate::shadow::x` paths did not change. Pure move, as for `host.rs`. `fanout.rs` was already there.

| Stage | Child | What lives there |
|---|---|---|
| 4 | `update.rs`, `under_writes.rs`, `stale.rs` | refreshing a copy from title memory (`update`, `copy_stale`, the take paths); ranges under flights; which pages are stale |
| 4 | `pretake.rs`, `snapshots.rs`, `snapshot_pool.rs` | the first whole copy while the title loads; snapshots and finds on the wide pool; the pool of snapshot buffers |
| 4 | `wide.rs`, `diff.rs` | the fork-join pool (`victory-wide-*`), first and last difference of two slices |
| 4, 5 | `card_room.rs`, `card_sent.rs`, `card_side.rs`, `hot_move.rs`, `write_combined.rs` | limits and room for card sides, what was sent and what is dirty there, spans and pieces of the compare, hot copies, write-combined ranges |
| 6 | `copy_back.rs`, `merge_back.rs`, `word_runs.rs`, `land_pieces.rs`, `relay_prep.rs` | shader writes coming back: copy-back, merges, compares by words, the per-copy landing job, `Prep` and `Flights` |
| any | `registry.rs`, `lookup.rs`, `loose.rs` | which copy covers an address (registered, loose, exact) |
| any | `shadow_keep.rs`, `let_go.rs` | the life of a copy and giving idle ones back |

## Module map of `watch.rs`

`watch.rs` (about 120 lines) keeps the page constants and re-exports the children (`pub` items by name, as `lib.rs` re-exports them); pure move. `bits.rs`, `notes.rs` and `writers.rs` were already there. The inline test modules became files, so test paths are unchanged (`watch::tests::...`).

| Child | What lives there |
|---|---|
| `journal.rs`, `noted_writes.rs` | the journal of title writes (note per page, parts of a page) and reading it |
| `asking.rs`, `standing.rs` | asking the write watch: once per submission, union, early asker, standing and carried asks |
| `block_state.rs`, `guard_book.rs`, `protecting.rs`, `ring_soft.rs`, `holes.rs`, `landed.rs` | guards of view memory: bit sets per block, the book of guards, protecting and opening blocks, resting blocks, holes, our own landings |
| `writing.rs`, `mapping.rs` | the title's writes and mapping calls (`title_memory_*`) as they reach the watch |
| `install_hook.rs` | the vectored fault handler and fault-ahead |
| `names.rs` | who holds which lock and what each fault waited for, for the flight record (`VICTORY_FLIGHT_NAMES`) |
| `tests.rs`, `*_tests.rs`, `test_books.rs` | test modules |

## Title behaviour

- The title has no swap chain. It sets a frame interval, waits for an origin event and presents the resource. Our `frame.rs` ticks once per interval and ignores event offsets and the "period" argument. The real in-flight limit is ours (`VICTORY_SUBMIT_FRAMES`, default 1, `queue/behind.rs:803`). Raising it should read about 0 ms, because the title waits only 1 to 3 ms at presents and our single line thread is the bottleneck (unrun check: `SUBMIT_FRAMES=3 SUBMIT_DEPTH=128`). A `SUBMIT_FRAMES=2` run was worse (see dead ends).
- The title's interval comes from a table, and 30 and 60 fps both give 33,333 us. The loader patches three sites (two frame-time loads and the simulation step, `victory-loader/src/frame_rate.rs`) so frame time, interval and the title's own limiter follow `VICTORY_FRAME_INTERVAL_MS`. A site whose bytes differ is left alone and logged. Without the simulation patch the game ran at twice the speed at 60 (run fps-1).
- Simulation time has a floor of one frame at the title's rate. Scripts and per-frame amounts also derive from the rate, so a different rate changes gameplay, not only pacing.
- Uncapped frames (`VICTORY_FRAME_INTERVAL_MS=0`) black out the indirect light (lt-uncap against lt-capped at the same 33 ms; memory note "uncap escurece"). The BVH builder was not the cause (air15 already had it off). The dt fix (`VICTORY_FRAME_DT_FIX=1`) gave 36.2 ms uncapped and 35.1 ms at 60 fps, and whether it brightens the scene was not decided (uncertain).
- Six title threads run at idle priority, including the streaming pager. Under load one ran about once in four seconds and loads finished 1.1 s late on average and 4.8 s at worst (run stream-3). We remap the lowest levels in `title_priority` (`victory-hle/src/modules/kernel.rs:418`). The shared defaults set `VICTORY_TITLE_PRIORITIES=0` in `apps/victory/play-defaults.txt:390` (loaded by `Play-VIctory.cmd:66`; not set directly in `Play-VIctory.cmd`). Check what it means in `kernel.rs` before assuming.
- The title maps one page per call, with about 100,000 views of one page. Mapping and unmapping wait on the process's address-space lock. In 143 s of stream2, 445,503 maps cost 20.1 s and 349,175 unmaps cost 32.6 s. Map and copy-pages freezes on streaming threads (45 freezes, 17 and 7.4 s summed) are not batchable. `VICTORY_MAP_LEAN` is on unless set to `0` (`xmem.rs:1150`). `VICTORY_SOFT_VIEWS` has a reader in `host.rs` and an entry in the launcher settings of `play.rs` with the value `copies`; its default and effect were not re-checked (uncertain, the draft said off).
- The title's main-thread fence wait is a polling loop on the console's monitor/mwait-style instructions, patched to nop/pause. Most of that thread's CPU is polling, not work. A `WaitOnAddress` replacement was proposed and not done.
- Console-only Zen 2 instructions (such as `clzero`) are emulated by a vectored handler (`victory-loader/src/console_insn.rs`). A new "illegal instruction at a title address" is probably another one of these.
- The title assumes DXR. It creates the BVH builder unconditionally and has no feature check. The builder is a console DLL that allocates nothing on the card. Result and scratch sizes come from its prebuild numbers (about 204 B per primitive for BLAS, 272 B per instance for TLAS). The title reads the compacted size a frame or two later and reallocates. Tightening the numbers saves at most about 0.1 to 0.3 GB (`<data dir>\rea\bvhbuilder.md`, static only).
- The title has no keyboard or mouse controls. The layer presents one stand-in gamepad fed by keyboard and every host pad. Removing it when a real pad appeared showed the disconnected screen.
- Input callbacks must not run under a lock the title holds. Enumeration reports present devices on the caller's thread before returning.
- The title opens its package as `G:\` and temporaries as `T:\`, and our file layer rewrites those. Its package files are read synchronously in 4 to 8 KB pieces. `VICTORY_FILES_BUFFERED=1` is set in `apps/victory/play-defaults.txt:427` (loaded by `Play-VIctory.cmd:66`; not set directly in `Play-VIctory.cmd`) and was compiled only: no measured effect.
- Console tier: Series X or S is read from the registry value `ConsoleMode` (`xsystem.rs`), and "is Series S" is a cached predicate used in about 68 places (count from the draft, not re-checked). Series S shrinks many caps (buffer sizes, pools, texture clamp). Static notes say Series S is only a bool, there is no dynamic resolution, and the GI target is screen divided by 4, 2 or 1, chosen by one small function. Findings call the Series S profile "not worth it" as a whole.
- Quality tunables come from text lines inside an encrypted archive and one patch on the lookup function can override any by hash. The system image and the `.rpf` table are encrypted and nothing was extracted, so do not spend time there. A `VICTORY_DUMP_TUNABLES=1` switch is not in the tree.

## Console facts (own words)

- A console compute wave takes quad derivatives like a pixel wave. Our lowering samples implicit-LOD compute at level 0, which affects about 730 compute programs (G-buffer resolves, sky). The fix is in the tree as `VICTORY_COMPUTE_IMPLICIT_LOD` (tests in `emit/compute_lod_tests.rs`). In a run (run of 28/11) it did not light the interiors, it made p95 worse and it put orange speckles on the image, so it stays off. The darkness of that night came from levels on demand (see above).
- The 32-bit sample mask of the pipeline description is known, but not the binary state piece or the graphics packet register layout, so those guesses in `native/pieces.rs` stay unconfirmed. Nine of ten logged "pieces" refusal reasons got exact answers from public AMD and Mesa docs. The extra-stage slot (mesh-shader stage, probably world geometry) stays open. A depth-bias fix shipped half done (parser accepted it, `state_of` ignored it), so always check the consumer.
- Ray-test instruction and BVH node layouts match the hardware doc and `bvh.rs`. Two console-only float formats have no host stand-in.
- The public DX spec describes batched asynchronous copies that avoid implicit sync between copies to one buffer. We never query that feature and have 69 `CopyBufferRegion` sites (count from the draft). Unmeasured lead (`<data dir>\public\dx-specs.md`).
- Console profilers do not run on the PC process; use Windows ETW.

## Lighting and image

- The no-RT ambient stand-in (`ambient.rs`) is the source of many visual faults: blocks, white clouds, black backlit characters, slow build-up after cuts. Knobs: `AMBIENT`, `AMBIENT_AIR`, `AMBIENT_SPREAD`, `AMBIENT_TRUST`, `AMBIENT_BACK`, `AMBIENT_CUT`.
- `VICTORY_AMBIENT=1.5` replaced 0.8 (walls and posters show at 1.5, with the same 33 ms p50, amb-a15 against lt-play). It is still dark away from windows. `AMBIENT_V2` costs nothing and did not fix that.
- With the game's RT on, the stand-in steps aside. A room was dark with the builder on in some runs (air15, fg1) and lit with it off. Do not generalise from one run. Commit `ba6d04a` turned RT on by default in the launcher, but `apps/victory/play-defaults.txt:144` sets `VICTORY_BVH_BUILDER=0` (and `Play-VIctory.cmd:116` also forces `0` when `VICTORY_RT_HOST=1`), applying the builder's memory switches at `Play-VIctory.cmd:128-133` only when it is `1`. Which default is intended is uncertain.
- With the builder off, every shadow ray misses, so lamp cones and sunlight fill the air. The canteen "slabs" explanation is a hypothesis. To settle it, take a `VICTORY_RECORD` capture with a `go` file, then `replay --pixel` and `--skip-shader` on the three fog programs.
- Frame generation darkening the picture is not established. The only controlled pair confounds `VICTORY_TEXTURE_NO_WAIT`, and texture counts differ (540 against 1126). The test to run is `VICTORY_AB=2` with frame generation on and off, same `NO_WAIT`, one still scene.
- Dark interiors: the worst case (a cell lit only by bounce light) was levels on demand (runs 1128-0220 and 1128-0237). What dark remains has these candidates: refused pipelines, auto-exposure under uncap, and missing translations (`s_pack_*_b16`, `POS_FIXED_PT` inputs). Neither the HDR path's exposure nor the plane-space decode is a cause (dead unless `VICTORY_HDR=1`).
- Compute-from-pieces gave a grey world, so the shared defaults set `VICTORY_PIPELINE_PIECES_ONLY=graphics` (`apps/victory/play-defaults.txt:442`). The resulting warning for that slot is a known gap.
- Wave32 dead-edge pruning must keep per-instruction lane guards or whole compute shaders vanish (black squares bug). `VICTORY_WAVE_WIDE` stays off because of loop-widening TDR risk (`docs/bug-journal.md`). Typed integer lowering must be scoped to `d16` buffer-format ops. A wave-read of quad neighbours needs helper lanes.
- Frame generation needs window focus, and the title's interface plane is 4K against a 1080p back buffer. A size-correct plane fixed the interpolation warning (fg2). `VICTORY_FRAME_GEN` (NGX path in `fg.rs`) and `VICTORY_FRAMEGEN` (Streamline) are different paths. `VICTORY_DLSS=1` means Streamline and needs `sl.interposer.dll`, while `ngx` (the launcher default) serves the title's FSR dispatch through NGX.
- With real 1440p: `--console series-x`, `VICTORY_DLSS=1`, `VICTORY_NATIVE_1440P=1`, `VICTORY_FRAMEGEN=1` (from the draft, not re-checked). The two DLSS mode parsers once disagreed on `ultra` against `ultraperformance` and both now accept either. The launcher default `VICTORY_DLSS_MODE` is `performance`.

## Stutters

- Micro stutters at 60 without frame generation (stutter60e-1128-0154, frames from DXGI Present events, 15 s):
  - the median frame is 38.4 ms and 21 % of frames are over 46 ms (max 84), 5 to 15 long frames a second;
  - the biggest cause is our own recording: `CopyTextureRegion` blocks 40 to 80 ms inside the NVIDIA driver (`dxgkrnl!WaitForSynchronizationObjectFromCpu`) in 16 of 68 long frames. It happens on the format-reinterpreting copies texture -> buffer -> texture, `host.rs` `record_twin_copy` (depth to colour twin, from `HostList::prelude` on victory-submit) and `texture.rs` `alias` (from `draw::readable` on the list threads);
  - the second is `relay_land` waiting for the card before results go back to the title, in 25 long frames.
  The earlier "stutter grid" of 33/66/100 ms came from sample-derived frame bounds and was wrong.
- Freezes of seconds in loading came from `MakeResident` being slow while free RAM fell to 0.4 to 5 GiB, not from the write watch or `VirtualProtect`. In ab-spread-1127-2307 there were 111,000 `MakeResident` calls (37.7 s in 4.5 minutes, longest 767 ms), mostly from per-list upload buffers. The bulk of those calls was not the uploads: `VICTORY_UPLOAD_POOL=1` took 100 of 20,000 from its pool and changed nothing (up1-1128-0440). About 180,000 of 214,000 waits for new memory in a 7 minute run (60.5 s) were the budget and batch buffers of host lists made again because the idle pool was held at 128 on a 32 GB PC. `VICTORY_IDLE_LISTS_WIDE=1` (512, launcher default since 28/11) cut lists let go from 43,405 to 78 and mapped-memory waits from 27.1 to 9.4 s (wide1b-1128-0522, docs/findings.md "New card memory waited for"). Read the diagnostics line "new memory waited for, by where it was asked for" before guessing at the next one.
- A refused card copy of a small constant fill (384 to 480 bytes, "a copy at its place in a list") cost one whole card frame (about 55 ms) per wait (rt1 logs). `cut_for` in `card_steps.rs` is the place and it is not fixed.
- Searching the title's address space for a free arena once cost 5 to 18 s a frame under a mutex and ended runs (rt-2, rt-4). After a failed search the code now waits before trying again (`memory.rs` `no_arena_before`).
- The launcher's loading set cut frames over 100 ms from 72 to 49 and over 250 ms from 32 to 11 in the first 120 s (s-base, s-fast, s-mine). The switches were not isolated one by one. `VICTORY_BUFFER_POOL=1` (shared default, `apps/victory/play-defaults.txt:408`) cut the loading heap pass from 4.9 to 1.6 s at a cost of about 1.5 GB RAM. `VICTORY_PIPELINE_SAMPLER_TABLE=1` (launcher default) stopped 1,000 to 1,600 pipelines being recompiled every run (st1-fill, st2-load). Watch the table fill (512 of 512 happened once).
- Load time is paced by the title. A 29 to 74 s burst writes about 12.5 GB over about 180k requests, and menus use 0.73 of 16 workers (vram2-1127-1851).
- Windows TDR matters: with `TdrLevel` 0 a slow host GPU frame freezes the desktop, with 1 it is a blue screen, and `TdrDelay` gives slow frames room (see `tdr.rs`).
- Under Windows commit starvation, `E_OUTOFMEMORY` aborts Rust. Pools back off 500 ms after a failed creation. The critical-commit line is under 1.5 GiB.

## Memory and the card

- Memory ways on this card (findings "Memory ways on the RTX 4070 SUPER", line 1017): CPU write through the BAR 22 GB/s, CPU read through the BAR 0.1 GB/s, card reads PC memory 27 GB/s, card copies inside its own memory 212 GB/s. The CPU may write card memory and must never read it.
- The BAR cannot be handed to the title because the driver maps it above 1 TiB and title addresses are 40-bit. `WC_IN_VRAM` (write-combined memory straight into VRAM) works but regressed hard: every CPU reader had to move, DirectStorage fell to 22 MB/s, and `GetWriteWatch` cost 150 to 250 ms a frame (wcv2 to wcv4). Review items to keep: the closed address-space window is too wide and blocks the title's 32-bit allocations, freed memory must be reused after the GPU finishes and not after a fixed 1.5 s, and `VirtualQuery` and `VirtualProtect` on the arena need handling.
- `VICTORY_CARD_BUDGET_MB=6800` was a self-inflicted regression (commit `d68a2bd`). The card refused copies of title buffers (704 turned down), a builder dispatch went from 0.15 to 22 to 42 ms and card time from 28.4 to 71.7 ms (rt-p4 against out-base). The shared defaults no longer set it (comment at `apps/victory/play-defaults.txt:225`). The replacement is `VICTORY_CARD_ROOM_FOR_ARENA=1`, set by default at `apps/victory/play-defaults.txt:229`. Treat any refusal of a card copy as a per-frame cost.
- Shrinking the targets' reserve backfired too. `CARD_ROOM_FOR_TARGETS_MB=1400` let textures take 1 GB more and the card went from 22 to 55 ms (vram2-1127-1851); the launcher leaves it at its 3,072 MB default.
- A room rule that never counts holes keeps the card near 97 % (`resource/room.rs` `room()`). Whether there is a cliff between 88 % and 97 % is unproven (two runs, arena size confounded). Texture blocks held about 45 % holes (2.1 to 2.4 GB of 5.1 to 5.8 GB).
- Of 9,392 live texture copies, 9,228 are shown by a descriptor slot. They cannot be moved or released because bindless reads in flight are not tracked on the CPU. A read-bit bitmap for freeing was judged unsound. Never null a shown slot.
- `VICTORY_POOL_RELOCATE` is inert when the card is past the room line, which every run so far was. `window_room_for` refuses silently past 80 % of budget.
- `VICTORY_TEXTURE_MAX_DIM=2048` is opt-in and off in the launcher (levels over it take no card memory; it softens textures at 4K output).
- Typical commit is 22 to 24 GB with 15 to 17.5 GB in memory. Command allocators weigh in commit (10 to 11 GB of write-combined blocks), not in RAM. Command allocators keep their high-water mark, so remaking them is a dead end. Bounding idle lists was what helped (p95 53 to 57 down to 46.8 ms).
- RT needs `VICTORY_BVH_ONE_ARENA`, `VICTORY_BVH_FAST_MEM` and `VICTORY_BVH_SIZES_SYNC` together (the launcher sets all three only when `VICTORY_BVH_BUILDER=1`). `RaytraceVBuffer` went from 33 to 41.7 ms to 1.97 ms and RT from about 49 to about 4.2 ms of card time (rt-p3). Sizes-sync must stay off in steady state or p90 spikes of +144 ms appear. These memory switches cost about 7 ms a frame when the builder is off (bis-bvhoff 40.0 against 47.0 ms).
- Never blackhole raw-address pages after repeated refusals, because unstreamed pages come back black. Keep the arena in the right resource state across joined lists, or the L1/TEX cache goes stale. Do not add a second SRV range.
- One skinning list went from 50.5 ms to 4.5 ms when its buffers moved from PC memory to the card. "In place" is not "on the card".

## Dead ends already measured

Read `docs/findings.md` "Measured and not worth it" before proposing any of these. Numbers are from this PC unless noted.

- Barrier precision (`VICTORY_BARRIER_PRECISE`): submit signal fell 36 to 26 ms but p50 rose 34.0 to 35.6 ms and p95 47 to 68 ms (bt0/bt3). Barrier elision would skip only about 5 % of waits (19 % at the very most).
- Submit lock split (lock1-1127-1716, 52.3 against 51.9 ms), protection-change batching (prot1-1127-1824, noise), `ASK_UNION` (+0.02 ms over 37 pairs, chain3), `JOIN_MORE` (-0.10 ms), `JOIN_SENDS` (-0.20 ms), `OPEN_AHEAD` and `COVER_RUNS` (0.0 and +0.2 ms), refresh memo and warm wake, `CARD_OVERLAP` and `STEPS_BESIDE`.
- `VICTORY_SUBMIT_PIPELINE` was dropped three times. The waits it removes return as waits on title memory inside heaps declared written whole. A real gain needs per-submission copy state or write ranges known to the byte.
- Kemerd thread settings (same p50 38.8 ms, worse p95 and p99 on 16 CPUs, `threads16`). Their 22 to 29 % figure applies to their machine.
- `VICTORY_SUBMIT_FRAMES=2` was worse (31.9 against 29.0 ms).
- `VICTORY_RENDER_SCALE=0.5` gave 32.1 against 32.9 ms. Rendering fewer pixels does not help while the CPU is the limit. Forced smaller GI resolution was worse (base 33.3, shift 2 at 38.3, shift 1 at 40.4 ms).
- The bus is not the wall: bus0 34.3, bus1 31.8, bus2 33.9 ms with PCIe traffic unchanged at about 5.2 GB/s.
- Driver shader compilation burned about 0.5 to 0.75 core for the first minutes, but dxc2 (compiler at 0 s) still gave 33.6 ms, so it was never on the critical wait chain.
- Merging `ExecuteIndirect` calls (mean run 1.25, 76 % differ in pipeline or table), a shared root-signature cache (only 4.8 % of per-frame sets follow a pipeline of the same layout), clamp-pass reduction (-0.15 ms, a pass costs about 20 us), warming title buffer copies on a low-priority thread (`HEAP_WARM`), mimalloc (not measured), cheaper clean-checks, windows in place (`PORT_POOL`, refreshes unchanged at 12,261 against 12,278).
- Shader micro-gains (wave sizes, fma, fast reciprocals, barrier removal) each gave under 0.1 ms. Exact RDNA float rules gave 0.8 ms. `VICTORY_NV_FLOAT` was judged not worth building. Button prompts and UI cost under 1 % of a frame.
- Cutting the copy-back does nothing until the submit thread works less than the landing thread (about 20 ms).
- A cross-queue group design always met the nearest measured neighbour. A joined writer and consumer become a "reads what they write" break that `host::joinable` refuses when output sits in title-memory-backed ranges.
- Dedicated cores for submit and relay were inconclusive (see threads). The 6 ms between an old and a new tree (bis-old 33.7, bis-5e10 47.8, bis-1505 47.0) was mostly the BVH memory switches, not uncommitted work.
- Wins that held: descriptor records left to the draws (280 to about 124 ms), card hash passes, preparing on its own thread, `VICTORY_THIN`, AVX2 compare of title bytes, fewer guard resets (69 to about 6 ms of thread time), `PORT_GUARD` -1.15 ms, `WIDE_MORE` -0.85 ms, `HEAPS_ON_CARD` -1.10 ms. The first two took the world from 34.5 to 31.5 ms. The design panel concluded that no single approach cuts 12 ms from the submit thread.

## Warnings that are not bugs

- "View heap capped at 1,000,000" is NVIDIA's own limit while the title's heap has 1,245,184 slots. No lost draw was found.
- "No stand-in for the indirect light: other tables" is the reflections miss variant, not diffuse light.
- "Recheck finding" spam is the title painting texture pages through other views (10,001 findings in 2.5 minutes, v2-1127-2257).
- About 99 % of "pages without a copy" are wild addresses outside the title's memory (hypothesis, out-walk and lock1).
- Of 25,782 stock shaders only 203 fail offline (198 are containers with no shader program). About 1,600 distinct play-time failures are pieces-built containers that exist only in memory, and the cause is not established.
- A pipeline refused for any reason means a draw that silently never happens, since there is no fallback.

## Mistakes not to repeat

- A premise held for hours was wrong: that small submit-thread switches could win while the title's 30 Hz limiter held most runs at 29 to 30 fps.
- Another agent's wrong claim nearly derailed work (`ExecuteIndirect`). Ask for a reproducible test on the right adapter before acting on a surprising claim.
- A worker that commits only counters and a log line is not the feature (`CARD_MERGE`). Reviewers rejected it.
- Reviewers found real bugs in nearly every switch, including a held draw with the next draw's constants, a ticket taken before the submission lock (deadlock), a signal order broken under tile maps, and a non-reentrant mutex taken twice on one thread. Run an adversarial review with code reading and a test on risky, unsafe or memory changes.
- Handoffs skipped gates at least once (only default-feature clippy, policy and touched-module tests had run). All four gates must pass. Separate "fails on main too" from "I broke it" before blaming a change.
- Do not report a diagnostics counter or a built switch as a win. Not run in the game: `CLEAN_FAST`, `CLAIM_PARK`, `ASYNC_COMPUTE`, `SHADER_HOT`, `HEAP_KEEP_FREE`, `DIRTY_PUMP`, `MAPPED_CACHE`, `ROOT_DEDUPE`, `DESCRIPTOR_FAST`, `MAP_SAME`, `UPLOAD_POOL`, `LAZY_LANDING` and others in `docs/findings.md` (several of these names are not in the main tree; verify before use).
- Which worktree branches were merged into main is not recorded. Check `git branch --contains` before relying on any switch.
- Do not port numbers from other forks. The RAZDA fork's submit figures (59.7 to 34.4 ms) came from AMD, 6 cores and an older base. Take ideas, not numbers. Worth keeping from it: heap binding release, input-layout guards, `MAP_SAME`, pipeline library store-later and the compute pipeline wait budget. Do not port the async periodic sweep or the throttled reaper. The audit is in `<data dir>\issues\razda-audit.md`.
- Do not copy the Kemerd fork's lighting or performance claims. Their release build ran at 22 fps (46 ms, no RT, warm cache, rt-test-11), which was not faster than ours, so performance is not the gap. Lighting is.
- Standing preferences of the owner: delegated workers use Sonnet, push only to `origin`, prefer faster loops (shorter live tests, several switches per load, one capture at the end), target 60 fps without frame generation, treat "dark" as a bug, and want an honest "I don't know" with a measurement plan. Repeated open and close of the game with no improvement irritates.

## Open questions

- Dark interiors and micro stutters (see Lighting and Stutters).
- About 180 MB a frame of PCIe receive traffic is unattributed.
- The remaining submit-thread cost (refreshes that copy, write-watch asking, steps) has no proven cut. Candidates built and unmeasured: `LIST_SUMMARY`, `DIRTY_PUMP`, parallel prep, `CLEAN_FAST` (check each exists in the tree first).
- Whether the 6 ms regression between the old tree and the newer tree beyond the BVH memory switches is explained.
- Whether pooled upload buffers fix the `MakeResident` freezes (the switch is not in the main tree).
- Whether RT should be on or off by default in the working-tree launcher (it is 0 there now; commit `ba6d04a` said on).
- Whether the HDR "enabled" value in `display.rs` is right on the console build.
- Decal-defrag pass left out via `VICTORY_LEAVE_OUT` (comment at `apps/victory/play-defaults.txt:140`; unset it defaults to the title's facts' `leave_out`): its gain was not measured (leave1 measured the loading screen).
