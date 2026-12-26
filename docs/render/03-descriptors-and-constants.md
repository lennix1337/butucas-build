# Descriptors, tables, samplers and constant buffers

Part 3 of the map of one frame. Written against the tree on branch claude/fps30-integ, 2026-12-01. "Inferred" marks what was read from names and comments, not proven by a run. File names are under `crates/victory-gpu/src/` unless a crate is named. The other parts: 01-frame-and-threads.md, 02-recording.md, 04-memory-copies.md, 05-submission.md, 06-landing.md, 07-textures.md, 08-pipelines-and-shaders.md, 09-present-indirect-rt.md, 10-tools-and-debugging.md.

## 1. What it is for

The title keeps its descriptors in its own memory, as 32-byte records in view heaps and 16-byte records in sampler heaps, and its shaders index those heaps by number. A Windows D3D12 shader cannot read such records. So for every title heap that a shader can see, the layer keeps a host heap with the same slot order, and makes slot i of the host heap from what the title wrote at slot i.

The same layer turns the title's constant buffers into something D3D12 accepts. The console wants a constant buffer on 16 bytes, D3D12 on 256. A table that holds constant buffers is therefore made again for each draw, in extra "dynamic" slots past the title's own, and the constant bytes go into scratch memory of the list on 256 bytes.

`VICTORY_DRAW_BIND_LEAN=1` avoids searching the freshly made table offsets for
non-table words and uses the host-copy offset already recorded in `Shadow`
where it is equivalent to a GPU-address query. No descriptor refresh or
resource hold is skipped.

`VICTORY_TABLE_ENTRY_CURSOR=1` walks the sorted first-declaration index once
in ascending slot order. The table reader's readiness key includes the
translation identity, root slot, store classification and tested depth;
the readiness stamp includes the list epoch and buffer/texture generations.
Deferred staging is not treated as ready. Full table hashes include slots
above 63 without an out-of-range bit shift.

`VICTORY_LIST_RESOURCE_KEEP=1` memoizes exact typed resource pointers in a
lazy 512-slot cache for each recording. A miss retains a strong COM reference
in the existing list hold vector, and a hit avoids another reference. A cache
collision is a miss, not an equality claim; the cache and holds die together
on reset. Descriptor heaps and other generic holds retain their original path.

`VICTORY_STAGE_LIFETIME=1` (off) observes a recording's serial from its first
bind through reset, abandonment or existing completion paths. The owner moves
with the draw state into the last detached part. The periodic line reports
live count, peak, oldest age and ended-owner prefix. It is not a verified GPU
completion watermark and does not control descriptor reuse. See the
[architecture migration plan](../architecture-overhaul-2026-12-09.md).

`VICTORY_NATIVE_STAGE_EPOCH=1` (off, native index ABI only) also retains
unpublished native kept entries until older recording owners end, in addition
to existing age and host retirement. It bounds admitted live and retiring
objects to 32,768 and falls back to list-owned descriptors on refusal. Only
materialized resources are admitted. `VICTORY_NATIVE_PRIOR_FILL=1` (off,
requires epoch lease) reuses an immutable vector only for a fully resolved
declared SRV table with matching exact record words, indices and recording
shape. Resolution and readiness/mirror work still execute. These migration
steps do not have qualified frame-time wins yet.

`VICTORY_NATIVE_STAGE_LOCAL=1` (off, requires epoch and active lease) replaces
the 131,072-entry legacy readiness cache with 4,096 bounded local entries.
Exact publication and record identity, heap generation, recording, depth and
source-change stamps gate hits. A miss performs uncached readability checks;
the older hash-only readiness cache cannot certify the new entry. Cache
storage and hit counts are logged; live frame-time benefit remains unmeasured.

## 2. Where it sits

Input, from the title (any title thread, inferred; the code does not name the callers):
- Device calls: `descriptor.rs::create_heap`, `create_cbv`, `create_srv`, `create_uav`, `create_placed_srv`, `create_placed_uav`, `create_sampler`, `create_sampler_x`, `create_rtv`, `create_dsv`, `copy_simple`, `copy`. Wired in `device.rs` (the method table, slots 0x70 to 0xa0 and 0x1e8, 0x230, 0x238).
- Raw writes: the title copies records into its placed shader-visible view heap as bytes, with no call. Only the write watch (`watch.rs`, through `Heap::written`) or renderer port 2 (`port_descriptors.rs`) reveals them.
- Draws and dispatches recorded on list threads, which ask for tables: `draw/tables.rs::State::tables`, `State::table_entry`.

Output, to the card:
- The host heap (an `ID3D12DescriptorHeap`, shader-visible) with a descriptor in each slot, made by `descriptor/host/mirror.rs::HostHeap::mirror` and the make functions behind it (`descriptor/host/make_views.rs`, `buffers.rs`, `desc.rs`).
- Table offsets that the bind code writes into the host root signature (the bind itself is part 02).
- Constant bytes in scratch memory, filled at submission: `host/deferred_work.rs::HostList::defer_constants`, `Host` step runner (the `Step::Fill` arm in `host/deferred_work.rs`), `host/card_steps.rs`.

Entry points by job:
- Make the host slot of a title slot: `descriptor/host/mirror.rs::HostHeap::mirror` (`mirror_inner`).
- Find raw writes and make their slots: `descriptor.rs::sync_heaps`, started by `begin_sync_heaps` and `begin_sync_heaps_after`.
- A draw's tables: `draw/tables.rs::State::tables`, `descriptor/host/slots.rs::HostHeap::dynamic_waiting`, `descriptor/host/listed.rs`: `make_listed_with`, `listed_run_write`, `flush_copies`.
- Constants: `host/list_scratch.rs::HostList::scratch_cached` / `scratch_held`, `defer_constants`, `defer_constants_viewed`, `defer_fill`, `fill_scratch`; `host/card_steps.rs::views`; `descriptor.rs::constant_slot` and `constant_slots`.
- Texture slots shown late: `descriptor/host/flip.rs`: `show_after`, `show_new_later`, `HostHeap::texture_slot_flip`, `texture_slot_show_after`, `mirror_after`, `texture_slots_flip`.
- Samplers: `sampler.rs::console` (console description to host description), `pipeline/host.rs::SamplerTail` and `sampler_block` (static samplers of a stage as a table in a tail of the sampler heap; part 08 owns them).

## 3. Threads

- Title threads: write records (a call, or raw bytes). A call makes the 12-byte record (`descriptor.rs::record`), then `mirror(handle)`, which finds the host heap through `SHADER_HEAPS` and either queues the index in `Heap::pending` (host heap not made yet) or calls `HostHeap::mirror(index, handle, false)`.
- The records thread, named `victory-heap-sync` (`descriptor.rs::begin_sync_heaps`). It runs `sync_heaps` in rounds: one asked for by each submission, and an early round after 4 ms of quiet (`VICTORY_HEAP_SYNC_EARLY`). It is kept on fast cores (`cores::keep_on_fast_cores`). It fans the work out to the view pool with `land::each_view` (the pool's threads are the "land pool", part 06). This thread is what the code calls "the thread of its own" beside the preparing.
- List threads (`victory-list-*`, `victory-wide-*` in docs/field-notes.md): run `State::tables` while a list is recorded. They take dynamic slots, make descriptors, read the views table. Each has its own thread-local staging heap (`ListViews` in `LIST_VIEWS`).
- The submitting thread (`victory-submit`): runs the step runner that fills scratch (part 05), asks for a round of the records thread, waits for it or lets the card wait (`VICTORY_HEAPS_ON_CARD`). The send thread (`victory-send`) can put the card's wait on the queue (`queue_wait` with `WaitSite::Heaps` in `host.rs`).
- The texture pass thread flips slots (`texture_slots_flip`) and sets `IN_TEXTURE_PASS` so lock waits are counted apart (part 07).

Locks, outermost to innermost as far as the code shows (inferred order; no document states it):
- `SHADER_HEAPS` (`sharded::RwLock`: every view the title makes looks here, some 17,000 a frame from several threads at once): shared while a registered heap is used (title writes, `sync_heaps`, `constant_slot(s)`); exclusive only when a heap is made or dropped. `Heap::drop` takes it, so a heap cannot go while a round uses it. After unregistering, it forgets the exact host generation's native free-slot pool. At `HostHeap` drop the diagnostic GPU range moves from the live registry to a bounded history of 64 scalar records; no COM object is held by the history. DRED prefers a containing live range and explicitly labels historical ranges as wrapper dropped, COM lifetime unknown. The pending write vector is relinquished on terminal host initialization, including failure.
- `VIEWS` (`sharded::RwLock`): shared for every lookup (`view_at`), exclusive for a new entry or a released resource (`forget`). Waits are counted in `LOCK_WAITS` (the "views" half).
- `HostHeap::made`: 512 padded mutexes, one per slot hash (`Made::lock_as`; `VICTORY_MADE_SPREAD` picks the hash). A slot is made under its lock.
- `HostHeap::textures` (queue of textures picked by index) and its `deferred` side queue (`VICTORY_QUEUE_DEFER`). Counted by `queue_site` in `QUEUE_LOCK`.
- `HostHeap::next` (dynamic slot ring; one mutex, or a few with `VICTORY_LT_DYNAMIC_STRIPES`), `kept` (one mutex per slot, or an atomic per slot with `VICTORY_HEAP_KEEP_FREE`), `waiting`, `away`, `copied`, `placed` (spans).
- Process statics: `FLIPS`, `NEW_PENDING`, `REQUEUED`, `PENDING_LIST_FLIPS`, `SYNC_ROUNDS` (mutex and condvar of the records thread).
- Per list: `Deferred` behind a light mutex (`HostList::deferred`), `Scratch` (`HostList::scratch` mutex), `SPARE` (shared chunk pool).

Who waits for whom:
- A submission waits for its round of the records thread: the submitting thread in `SyncedHeaps::drop` → `wait_round`, or the card does, on `ROUNDS_FENCE` (`SyncedHeaps::on_card`, with `VICTORY_HEAPS_ON_CARD`). Waits are summed in `SYNCED[6]` ("ms waited for" on the log line).
- A list thread that finds no dynamic run settles flights (`host::settle_for_fence`), then may sleep up to 4 ms (`DYNAMIC_WAIT_MS`), then the draw is dropped. After a fruitless wait, others skip waiting for 50 ms.
- The records thread does not wait for list threads. A round takes slots under `made` locks and so can make a list thread wait for a slot.

## 4. Data

### 4.1 The title's records (title memory)

- View slot: 32 bytes. Our record is the first 12 bytes: `[VIEW_TAG, i, generation]` (`VIEW_TAG` is the bytes "vVIE"). The title copies the whole 32 bytes as bytes, so the record survives title-side copies. The other 20 bytes are not ours, except with `VICTORY_NATIVE_DRAW` (off in the launcher), which adds 5 words (`record` in `descriptor.rs`).
- Sampler slot: 16 bytes, same idea (`View::Sampler` 13 words, `View::ConsoleSampler` 27 words).
- Render target and depth views: our own `RtvRecord` with tags "vRTV" and "vDSV"; stride 112 by default (`rtv_stride`; `VICTORY_RTV_STRIDE_128` asks for 128). Not mirrored on the host heap here (inferred: parts 02 and 09 read them for targets).
- The top two bits of `generation` say what the 62 bits are (`KIND_SHIFT` = 30): 0, an entry `i` of the views table at that generation; `CONSTANT` (1), a constant buffer view named whole (47 address bits, 15 size bits); `PLACED` (2), a view of placed memory (40 address bits, 22 bits for the shape number). The thread that makes a placed view remembers the numbers of the shapes it made (`descriptor/seen.rs`, 2,048 places a thread: a shape keeps its number for the run), and asks `VIEWS` only for one it does not. With `VICTORY_VIEW_INLINE=0` every view is a table entry again.
- Heap memory: a placed heap (the title's own memory, address and size in the extended description) has `Heap::start` in title memory and no `memory`. A plain heap gets zeroed memory (`Memory::zeroed`). Only placed shader-visible heaps get a write watch (`Heap::written`, `watch::track`).

### 4.2 The views table (our PC memory)

`descriptor.rs::Views` in static `VIEWS`: `list` (view and generation per entry), `index` (view to entry), `by_resource`, `free`, `shapes`, `ownerless`. An entry of a view of a resource object lives as long as the resource: `forget(resource)` bumps the generation, so records that name it read as stale. Entries without a resource (constant and placed views that did not fit a record) are capped at 2^20 (`VICTORY_OWNERLESS_VIEWS`). `View` variants: `Constant`, `Shader`, `Unordered`, `Sampler`, `ConsoleSampler`, `Placed`.

### 4.3 The host heap (card side) and its CPU shadows

`descriptor/host.rs::HostHeap`, one per shader-visible title heap, made on first use (`Heap::host`): a host heap of 100 MB or more of commit was too much for the title's boot.
- `heap`: the shader-visible `ID3D12DescriptorHeap`. The driver owns where descriptors live; which memory that is was not measured (inferred: the card reads it).
- Layout of a view heap: slots 0..`count` mirror the title's; `dynamic` more after them for tables made afresh (`DYNAMIC` = 2^18, up to `VICTORY_DYNAMIC_SLOTS`; 524,288 in the launcher); a null slot at the end (`view_heap_limit`); with raw twins (`VICTORY_RAW_VIEWS`, needs a host that takes 2^22 views) a second block from `RAW_TWINS` = 2^21 holds a raw view of each buffer view and of each constant buffer view, which shaders read as raw bytes. The title's own count is capped to what the host takes (`PORTABLE_VIEWS` = 1,000,000 on a capped host; the log says `E-DESC-VIEW-HEAP-CAPPED`).
- Sampler heap: `count` title slots plus a tail of `VICTORY_SAMPLER_TAIL` slots for tables of static samplers (`sampler_tail`). `dynamic` stays 0.
- `made`: per slot the record key (generation in the high word, entry in the low) the slot was made from. `quick` is an atomic copy of it for a lock-free "already made" test (`VICTORY_QUICK_MIRROR`).
- `kept` / `kept_free`: the host resource each slot shows. Held while the slot shows it, because shaders index the heap directly and a freed resource read there is a GPU page fault.
  With `VICTORY_HEAP_KEEP_SPARSE=1`, stable 64-slot pages are allocated lazily on a nonempty write or explicit guard. Missing-page reads, clears, sweep and prefetch do not allocate. The existing mutex/atomic-pin and retirement protocols are unchanged; returning a dynamic slot still retains its resource until rewrite or the two-pass null sweep. Pages never shrink until heap destruction. Backing storage is the page directory plus actual allocated slot pages, not GPU descriptor memory; at full occupancy it is larger than dense storage.
- `copied` (PC memory, `count × step` bytes, made on first use): the records as the last round saw them, to find the changed ones (`Copied::changes`, `changes_in_place`). Inferred size: 32 bytes × title slots, tens of MB.
- `tabled` (atomic per slot, frame stamps): a draw read this slot through a table in that frame. `waiting`: new records that wait COPIED_GRACE = 4 frames for a draw. `textures`, `buffers`, `placed`: the queue and sets for texture and buffer slots that shaders may pick by index (part 07).
- `strides`: an upload buffer with a dword a title slot, for shaders that pick buffers by a computed index: a buffer view's bytes per element and format kind, 0 for a constant buffer view, `VIEW_NOT_CONSTANT` for anything else (a texture, a null view, a slot nothing was made in). A shader loads constants from a picked slot only where the dword is 0, so every write of a slot writes its dword, and a path that makes a constant buffer view writes 0.

### 4.4 Per-thread staging (`ListViews`)

`LIST_VIEWS` is a thread-local non-shader-visible heap of 8,192 slots (two per entry: view and raw twin), keyed by the 12-byte record, with the view, the kept resource and what is known of it in this recording (`Listed`: ready epoch, depth tested, tabled). A draw's table slot is then a descriptor copy from that heap into the shader-visible slot (`CopyBatch` → `CopyDescriptors`). With `VICTORY_VIEWS_PERSIST` (or `VICTORY_TABLES_FAST`) entries of buffer views outlive their recording. Every path that takes an entry of an earlier recording checks it first (`ListViews::persisted`), the direct path's too. A raw view of bytes in the card's memory does not pass through it (`window.rs`, section 5.3 step 7). `staged()` is a second, per-thread slot used as the place where a descriptor is made before it is copied (`HostHeap::at` and `put`).

### 4.5 Constants: where the bytes are

With `VICTORY_NATIVE_R2` (the player: 2) nearly every constant lies in the card's mapped heap and is not filled by the
CPU: `State::tables` asks `HostList::card_fill_at_based`, which names the source from the address alone
(`native_r2::source`: the heap is one buffer, and every copy over that memory is it, at that place), records a
`CopyBufferRegion` into a chunk of the list's own on a list of copies that runs in front of the list
(`HostList::card_copies`), and makes the slot's constant buffer view over the chunk, which the list lends and does not
clone. The same bytes asked again at the same list epoch take the same place (`VICTORY_CARD_FILL_ONCE`).

**A copy in front of the list is right only for bytes the list does not write itself.** `HostList::card_fill_any` takes
constants from a host copy, and the title has some of them copied there by the very list that reads them: in front of the
list the copy read the frame before's. `host/card_order.rs` keeps the ranges the list's copies and shaders write on the card
(noted in `Shadow::gpu_writes`), and a constant in one of them is copied at the place of the read
(`HostList::fill_at_place`, `VICTORY_CARD_FILL_ORDER=0` off; [findings](../findings-probe-life-2026-12-24.md)). It leaves
the source in the state the list's writes put it in (`HostList::note_card_copy` after a copy, unordered access else). The two
other card fills (`card_fill_at_based`, `fill_scratch` over the card's heap) are still made in front.

For a constant buffer in a table outside the card's heap (`VICTORY_PORT_CBV` off):
1. The title's CPU writes the bytes into its ring in title memory (16-byte aligned).
2. `State::tables` takes scratch from the list: `HostList::scratch_cached` gives GPU address, CPU pointer and chunk base in a `Chunk` of 4 MiB (`SCRATCH_CHUNK`; the first chunk of a list is 256 KiB with `VICTORY_SCRATCH_POOL`). The chunk is upload memory, or card memory the CPU maps (resizable BAR), up to `VICTORY_SCRATCH_BAR_MB` (1,024 in the launcher) while a fifth of the card's budget stays free (`scratch_on_card`). A request over 4 MiB gets an upload buffer of its own.
3. `defer_constants` records `Step::Fill(dst = scratch CPU pointer, src = title address, len, FillTo::Slot(heap, slot))`. Nothing is copied at recording.
4. The dynamic slot is made as a CBV over the scratch range (`constant_made_held` with `VICTORY_CBV_FAST`, `constant_made_from` otherwise), and its raw twin as a raw SRV of the same range (`constant_made_with`).
5. At submission the fill is done in one of two ways:
   a. On the CPU: `copy_mapped(dst, src, len)`, one memcpy from title memory into scratch, on the submitting thread or, with `wide_fills`, noted for several threads (`batch.note_fill`). One hop, bytes cross the bus once if scratch is card memory, and are read over the bus by the shader if scratch is upload memory.
   b. On the card, with `VICTORY_CARD_STEPS` 1 or 2 when flights in the air may write the source: the bytes are copied from the source's host copy (card side) into a buffer of ours ("between"), and the slot is pointed at it (`constant_slots` after the list). The fill's scratch bytes are not written (the step is "taken", `card_steps::plan` and the `taken(i)` test in the runner).
6. With `VICTORY_PORT_CBV_CARD` (needs port 5; off) the slot shows the bytes in the host copy on the card at the title's offset, and no fill is made unless `card_steps::views` finds the submission in the way (`FillTo::View`, `Viewed`).

### 4.6 Fills read an address, and PLACED_FORWARD changes which

`Deferred::forward` lists copies done at their place in a list (`host/place.rs`). With `VICTORY_PLACED_FORWARD` a later fill that lies wholly inside such a copy's destination reads the copy's source instead (`Deferred::forwarded`). The bytes are the same; the point is that the fill no longer waits for the flight that wrote the destination. `unforward` ends the shortcut when something else writes the range. Only a fill pushed through `defer_constants`, `defer_fill`, `defer_fill_buffer` or `defer_constants_viewed` is forwarded.

## 5. Step by step

### 5.1 When the title writes a view (any time)

1. `create_*` writes the record (`descriptor.rs::record`, 12 bytes, unaligned) into title memory; for a CBV or placed view it names the view whole (`constant_words`, `placed_words`), else it takes or makes an entry (`Views::entry`).
2. `mirror(handle)` looks the heap up in `SHADER_HEAPS`, tells renderer port 2 (`port_descriptors::mark`), and either pushes the index to `Heap::pending` or calls `HostHeap::mirror(index, handle, false)`.
3. `mirror_inner`: if the slot was made from this record (`quick`) return. Else under the slot's lock: no view → make the slot null. A new view → `note_buffer_inner` (marks stale older views of the same memory), then:
   - a buffer view, or a texture view waiting for its host copy, is not made now (`later`): the slot is made null and waits for a draw (`for_draw`) or `make_waiting` / the texture pass;
   - a view of a texture the slot already shows another version of: kept (`VICTORY_KEEP_VIEWS`, `keep_shown`);
   - with `VICTORY_SHOW_NEW_LATER` and submissions begun before the texture was made: the slot shows the neutral texture (or what it showed), and a `Flip` is queued for when those submissions have finished;
   - otherwise `make_twinned` builds the descriptor (CreateShaderResourceView etc.; samplers through `sampler::console` or a plain `CreateSampler`).
4. Descriptor copies (`copy_simple`, `copy`): `copy_slots` moves the bytes with `titlewrite::put`, then `mirror` is called for each destination slot.

### 5.2 Raw writes (the title's frame allocator fills tables as bytes)

1. No call. The write watch marks 64 KiB pages (or, with port 2, patched stores mark slots in `port_descriptors::MARKS`). The blocks of the table ring (`r2gap`) that are being filled are open and told as written at every asking, with no write fault (part 04, section 4.3).
2. At each submission (and every 4 ms when idle) the records thread runs `sync_heaps`. For each registered placed heap with a host heap:
   a. `copied_before(frame)`: records found some frames ago that no draw read since get mirrored now (`COPIED_GRACE` 4 frames).
   b. Take the changed ranges: `written.take(start, end)` (the watch), or the marks plus a few pages "asked" for check (port 2; `ask_due`, `to_check`).
   c. Pieces of 8 pages (or 256 records) go to pool threads: read each page's records (in place with `VICTORY_SYNC_IN_PLACE`, else copied through `read_into`), compare with `copied`, collect changed indices (`changed_slots` limits to host slots).
   d. For each changed index: a record of a slot a draw read through a table within 8 frames is left to the draws (`copied_tabled`); a buffer or placed texture view is put in `wait` (noted for 4 frames); a no-view in a slot that shows none is skipped; the rest are `make`'d.
   e. Mirror the "make" list in parallel (`HostHeap::mirror(index, handle, false)`).
3. Counters go to `SYNCED` and `SYNC_SPLIT` and are printed by `sync_line`.

Renderer port 2 replaces the page scan only if all six known title store sites were patched. Missing facts or a partial
installation leave the ordinary write-watch scan in charge. Its native stores load one immutable `(start, len, slots,
chunks)` snapshot, even if the placed heap is released and replaced during a store. The imported `memcpy`, `memmove`
and `memset` wrappers mark every descriptor slot touched by their destination range, including partial writes and
overwrites with non-view records, and so do the landing and lazy landing for card writes they put into the heap (`land.rs`, `lazy.rs`; not
the `VICTORY_LAND=0` path). The map is a
byte a slot, taken eight slots to a locked exchange. The writer list is not known to be complete
([findings-up-records](../findings-up-records-2026-12-23.md)); a periodic page check catches writers not named by the hooks. A view it finds with no mark is
judged two frames later (a mark is set after its store, and the check runs beside the recording); if none told of it,
subsequent frames ask the write watch every frame and inspect every pending changed page, even with
`VICTORY_PORT_DESCRIPTORS_CHECK=0`. This is a correctness fallback and can cost more than the marked-slot path.

### 5.3 A draw's tables (list thread)

With `VICTORY_TABLE_FILL=1` (off) the loader hooks the title's two table fillers, which note each table's layout record (`victory_core::table_fill`), and each table made afresh is compared with it (`table_fill.rs`, stats line `table fill census`). A census only: no table or picture changes.

For each root table group of the draw's plan (`State::tables`):
0. With `VICTORY_TABLES_INPLACE` a table with a CBV whose every constant can be read where it lies is not made afresh (`State::constants_inplace`, `constant_inplace`): the title's slot is made from its record (`HostHeap::mirror`, as a CBV of the host copy at the constant's address, or as the raw twin where the host has twins), the list refreshes the range (`shadow.refresh`) and notes it (`HostList::note_inplace`, `host/inplace_notes.rs`); the table goes through step 1's "other tables" path. Not in place (made afresh as before): a shader that picks slots by a computed number, a constant not on 256 bytes of its copy (no twins), not in title memory in place or a card copy, written over by the list before the draw. Counts: the `tables kept in place` line.
1. Decide whether the table is made afresh: it has a CBV (`group.has_cbv`), or `needs_snapshot`. Other tables are not made afresh; their entries are brought up to date in place (`table_entry`, once per list epoch with `VICTORY_TABLE_ENTRY_ONCE`) and the draw uses the title's own slot numbers.
2. Compute the table length n from the largest dword the shader reads and the slots picked through root constants (`group.indexed`). If n > `DYNAMIC` or the table runs past the title heap: warning `E-GPU-DRAW-FRESH-DESCRIPTOR-TABLE-EXCEEDS`, skipped.
3. Key = (table address, n, hash of the records of the slots wanted). With `VICTORY_TABLE_NAMED` only the slots the shader reads are made (`group.named`, `table_reads`); a shader that computes its slot gets the whole range. With `VICTORY_TABLE_KEY_WANTED` the key hashes only those slots.
4. If the key is in `fresh_tables` (same list): with `VICTORY_CBV_SNAPSHOTS` (on), if the list has written title memory since and the write touches one of the table's constant buffers (`HostList::written_over`), forget the entry and make the table again, so its bytes are taken after that write. Else reuse its first dynamic slot, make only the slots this reader wants and the table lacks, and bring up to date what this reader reads (`readable`). With `VICTORY_READY_VIEWS` and an equal epoch and reader nothing is done again.
5. Not known: `host.dynamic_waiting(n)` takes n dynamic slots from the ring (`HostHeap::dynamic`: a run found in a bitmap from a rotating cursor, `free` and `too_long` skip hopeless searches). No slots: the table's offset is `u32::MAX` and `bind` drops the draw (counted in `DYNAMIC_STATS[3]`).
6. Tell the title's own slots of this table that a draw owns them (`slot_tabled`) so the texture pass leaves them.
7. For each slot k to make: 
   - A raw view of bytes that lie in the card's memory (a draw's constants, `VICTORY_NATIVE_R2`): made from the words of its record alone (`HostHeap::window_at`, `descriptor/host/window.rs`). No view is looked up in the views table, no host copy is looked for and nothing is brought up to date. The thread keeps 1,024 such descriptors by place and size, which never go stale.
   - With `VICTORY_LIST_VIEWS` (on): `make_listed_with` finds or builds the descriptor in the thread's staging heap and queues a copy into the slot (`CopyBatch`, flushed once per table by `flush_copies` as `CopyDescriptors` runs). A record not seen before in this recording is built (`ListViews::build`). With `VICTORY_TABLE_REST` (off), a table whose non-constant slots equal an earlier table's copies those descriptors as one run (`listed_run_write`).
   - A constant buffer view (`View::Constant`): take scratch (step 4.5), `defer_constants`, make the CBV and raw twin over the scratch range. With port 5 in place: no scratch, a raw twin over the title's bytes (`constant_raw_at_known`).
   - Any other view: `make_at` or the listed path; texture views are told to the queue (`texture_slot_tabled`) and made in place for shaders that pick by index (`mirror_after`, which may defer the show with `VICTORY_SHOW_AFTER`).
   - No view: a null slot, and `E-GPU-DRAW-TABLE-ENTRY-WITHOUT-VIEW` once if the shader reads the entry.
8. Return (root parameter, first slot × 32) pairs; the bind code turns them into host GPU handles with `HostHeap::gpu_handle`.
8a. With `VICTORY_THIN_VERIFY` (launcher 1): each descriptor record this translation reads (the slot's three-word record, `descriptor.rs` and two places in `draw.rs` call `thin::looked_at(handle, words)`) is noted once a chunk with its words. The title may write those slots again until it submits the list, so the records are read again at the submission (`thin::Recording::run`, `record_now`); if one is another, the recording is translated anew (02, section 5.2 steps 6a to 6c). With `VICTORY_THIN_RING_LOOKS` (off) the records inside a table of the ring (`r2gap`) are neither stored nor read again: the title writes such a table once, before any word names it, so only a slab entered again (a lap count a slab) can change them. Without it the draw gets another draw's constants or views (79 lists a second, lk2-1201-1508).
9. When the list has run: `State::tables_done` gives the slots back (`release_dynamic`) and clears `fresh_tables`, `rests`; the list's holds go to the retire queue (`let_go_holds`). At a cut of the list (`State::replay`) `fresh_tables` is cleared too (`CBV_SNAPSHOTS[1]`).

### 5.4 Submission

1. Before the lists are sent, the submitting thread asks for a round: `begin_sync_heaps` (or `begin_sync_heaps_after(mark)` when renderer port 7, `port_journal`, knows the round the title's submit needs; `round_after_now` is asked at the title's submit). With `VICTORY_HEAP_SYNC_FIRST` (off) the round starts before the steps are planned.
2. The step runner (host/deferred_work.rs, the `Step::Fill` arm) does fills (4.5 step 5a), or `card_steps` does them on the card (5b). `FillTo::View` fills that are viewed are skipped.
3. `SyncedHeaps::on_card` turns the wait into a queue wait on `ROUNDS_FENCE` (with `VICTORY_HEAPS_ON_CARD`), else the thread waits (`drop`).
4. `descriptor::make_waiting` makes the slots that waited for a texture's host copy, before the lists that may read them run.
5. Slots queued by `show_after` / `show_new_later` are flipped (made from the new record) by `texture_slots_flip` once their submission has finished (`crate::host::submissions().1`).

### 5.5 The buffer views picked by index

Shaders that index the heap read a buffer through whatever host descriptor the slot holds, so the host copy under it has to be refreshed though no draw's table names it (`draw/heap_buffers.rs::heap_buffer_pass`, once a frame on `victory-aside`). The pass looks at the slots written since the last one and, with `VICTORY_HEAP_SPREAD`, a sixteenth of all buffer slots. A slot of that sixteenth is left as it stands (`heap_verdicts`) when its record is the one its range was found from and its host slot was made from, the view lives, no table holds it and the range's copy is not dead; what the look would find again is what the slot shows. A written slot, and every sixteenth look of a slot (so every 256th pass), is looked at in full. `draw/heap_buffers/pass_bench.rs` compares the two (refreshes, and thread time).

## 6. Switches

Read styles (`switch.rs`): "toggled!" is on unless the variable is `0`; "toggled_off!" is off unless set and not `0`; "asked_for!" is off unless `1`. All three are read once, and in builds with the `ab` feature a switch named in `VICTORY_AB` is flipped live in 2 s phases. Plain `std::env::var` reads are once. "Launcher" is `Play-VIctory.cmd` (a line "if not defined X set X=v"). Doc comments in the code often say "off by default" for what the launcher turns on; the table gives both.

| name | launcher | what it changes | read |
|---|---|---|---|
| VICTORY_HEAP_SYNC | not set (on) | `0` stops `sync_heaps` (raw writes never mirrored); `all` mirrors every new record at once instead of leaving draw-read ones to the draws (`copied_waits`) | once, two readers |
| VICTORY_HEAP_SYNC_ASIDE | not set (on) | the round runs on `victory-heap-sync`, not in front of the submission | once |
| VICTORY_HEAP_SYNC_EARLY | not set (4) | ms of quiet before an early round; `0` none | once |
| VICTORY_HEAP_SYNC_EARLY_BACKOFF | not set (off) | after an empty round the next early one waits 4 times as long | toggled_off, live in ab |
| VICTORY_HEAP_SYNC_FIRST | not set (off) | begin the round before steps are planned | once (`switch::on`) |
| VICTORY_SYNC_IN_PLACE | not set (off) | read changed pages in place, compare as read | toggled_off |
| VICTORY_HEAP_WATCH | not set (off) | `sync_heaps` copies of a changed page only the records it compares, and not a page with no host slot; stats line "heap watch" | toggled_off |
| VICTORY_HEAP_WATCH_ASK | not set (off), needs HEAP_WATCH | `sync_heaps` asks the watch only to the page that holds the last slot with a host counterpart | toggled_off |
| VICTORY_SYNC_FINE | not set (off) | 2 pages / 64 records a job, not 8 / 256 | once, ab-pickable |
| VICTORY_HEAPS_ON_CARD | 1 | the card waits for the round on a fence; the submitting thread goes on | toggled_off |
| VICTORY_PORT_DESCRIPTORS (+_CHECK, _EVERY) | not set (off) | renderer port 2: marked slots if all six stores are patched, else normal page scan; fallback checks 16 pages every 8 frames | once |
| VICTORY_PORT_JOURNAL | 1 | renderer port 7: the round a submission needs is known (`round_after_now`) | toggled |
| VICTORY_VIEW_INLINE | not set (on) | constant and placed views named whole in the record | once |
| VICTORY_OWNERLESS_VIEWS | not set (2^20) | cap of entries without a resource; 0 keeps all | once |
| VICTORY_RAW_VIEWS | not set (on) | raw twins block; needs a 2^22 host heap | once |
| VICTORY_RAW_VIEW_CLAMP | not set (on) | bound dynamic raw views to the host buffer width | once |
| VICTORY_LENT_HEAP | not set (on) | the biggest view heap is lent to lists without one (`lent_heap`) | once |
| VICTORY_DYNAMIC_SLOTS | 524288 | most dynamic slots; on a capped host only if set, up to half the heap | once |
| VICTORY_DYNAMIC_WAIT | 1 | a refused table waits up to 4 ms for slots | toggled |
| VICTORY_LT_DYNAMIC_STRIPES | not set (1) | 2 to 8 locks for the dynamic ring | once |
| VICTORY_TYPED_VIEW_SLACK | not set (on; `=0` off) | a typed buffer view (not raw, not structured) reaches 4 KiB past the title's last element, within its host copy (`descriptor/host.rs::with_slack`): the console does not stop a typed access there, the host dropped writes and read zero (squares in the sky) | toggled! |
| VICTORY_THIN_RING_LOOKS | not set (off) | records in ring tables are not stored nor looked at again at the submission; a lap count a slab is (section 5.3 step 8a, 02 step 6a) | toggled_off! |
| VICTORY_SHOW_AFTER | 1 | a slot that would show a texture new to it shows the neutral texture until its upload has run | once |
| VICTORY_SHOW_NEW_LATER | not set (off) | same for textures made while earlier submissions may still read the slot | once, ab-pickable |
| VICTORY_FLIP_REQUEUE, VICTORY_FLIP_CHANGED_REQUEUE | 1, 1 | late flips asked again; dropped-as-changed ones made due in the queue | asked_for |
| VICTORY_KEEP_VIEWS | not set (on) | a slot keeps showing the older view of the same texture while the new one waits | once |
| VICTORY_KEEP_SHOWN | 3 | what may stand in for a new texture view while it waits: 0 nothing, 1 same kind, 2 same dimension, 3 same dimension and component class (`keep_shown`; unset in code means 1) | once, ab-pickable |
| VICTORY_QUICK_MIRROR | not set (on) | lock-free test in `mirror` | once |
| VICTORY_NOTE_FAST, VICTORY_MADE_SPREAD | 1, 1 | fewer locks on slot writes; hash spread of slot locks | toggled_off |
| VICTORY_QUEUE_DEFER / _MARKS / _HOST_TEXTURES | not set (off, on, on) | texture queue lock and marks (part 07) | asked_for / once |
| VICTORY_TABLED_TEXTURES / _TABLED_REREAD | not set (on / off) | slots read through tables leave the queue | once |
| VICTORY_HEAP_KEEP_FREE | not set (off) | atomic per slot for kept resources; cannot flip live | asked_for, at heap creation |
| VICTORY_HEAP_KEEP_SPARSE | 1 (code default off) | lazy stable pages for either kept-resource store; cannot flip live | asked_for, at heap creation |
| VICTORY_KEPT_MOVE | 1 (code default off) | transfer an already-owned COM resource into a changed slot, avoiding the redundant clone and release; same identity, locks and retirement | asked_for! |
| VICTORY_VIEW_HASH_INDEX | 1 (code default off) | hash to canonical view IDs, compare full keys on hits and collisions, unchanged generations and retirement | at registry creation |
| VICTORY_VIEW_SHAPE_COMPACT | 1 (code default off) | lossless 52-byte inline shape backing and exact hash index; saturated dictionaries keep a full shape at the same inline ID | at registry creation |
| VICTORY_LIST_HOLDS | 1 | the list holds each resource once, slots own nothing | toggled_off |
| VICTORY_LIST_VIEWS | not set (on) | per-thread staging of descriptors | toggled |
| VICTORY_VIEWS_PERSIST, VICTORY_TABLES_FAST | not set (off) | staging entries outlive their recording | toggled_off |
| VICTORY_TABLE_LEAN | 1 | leaner slot writes, holds by pointer, copies batched as runs | toggled_off |
| VICTORY_LISTED_LEAN | not set (off; on with TABLE_LEAN) | lean slot write forms | toggled_off |
| VICTORY_TABLE_NAMED | 1 | tables made only of the slots the shader reads | toggled_off |
| VICTORY_TABLE_KEY_WANTED | not set (off) | table key hashes wanted slots only | toggled_off |
| VICTORY_TABLE_ENTRY_ONCE | 1 | an entry up to date at this list epoch is not walked again | toggled_off |
| VICTORY_READY_VIEWS | 1 | a table made and read at this epoch is not walked again | toggled_off |
| VICTORY_TABLE_REST | not set (off) | tables share descriptors of non-constant slots | toggled_off |
| VICTORY_DESCRIPTOR_FAST | not set (off) | fewer COM calls on CBV writes, runs of copies | asked_for |
| VICTORY_CBV_FAST, VICTORY_SRV_FAST | 1, 1 | scratch buffer cloned once per table; SRV writes without a clone | toggled_off |
| VICTORY_CBV_SNAPSHOTS | not set (on) | a table made again when the list wrote over its constants | toggled |
| VICTORY_SLOT_HOLDS | not set (on) | a constant slot owns the scratch buffer it shows | once |
| VICTORY_SUBMIT_SCRATCH | 1 | scratch of submission steps (steps and card steps) | toggled_off |
| VICTORY_SCRATCH_POOL | not set (on) | lists share scratch chunks (256 KiB first chunk, 4 MiB after) | once |
| VICTORY_SCRATCH_BAR_MB | 1024 | MB of scratch in card memory the CPU maps; 0 none | once |
| VICTORY_SPARE_CHUNKS_WIDE | 1 | keep 512 MiB of spare chunks, not 128 | asked_for |
| VICTORY_TABLES_INPLACE (+_CENSUS) | not set (off) | a table with constant buffers is the title's own, like one without: each constant buffer's view is made in the title's slot (the card reads the host copy where the bytes lie), the draw brings the range up to date; only where every constant lies in title memory in place or in a copy in the card's memory and, on a host without raw twins (this PC: views capped at 1,000,000), on 256 bytes. A write of the list over a noted constant after its draw has the recording translated anew without the switch (`list/thin.rs`, needs `THIN_VERIFY`). `_CENSUS=1`: the stats line without the switch, with the title's constant views by alignment | toggled_off; asked_for |
| VICTORY_CB_ALIGN256 | not set (off; read once by the launcher program, `apps/victory/src/run.rs`) | the loader changes the title's constant block allocations that name 16 (ten with `=1`, three of them on the contexts' second chunk, same bump function) to ask 256 bytes of alignment, not 16 (`victory_loader::cb_align`; sites are facts in the title folder), so a constant lies on 256 in its host copy and `VICTORY_TABLES_INPLACE` can keep its table; the padding (about 640 KB a frame) comes from the title's chunks | the stats line of `VICTORY_TABLES_INPLACE` (`on 256 bytes`, `not on 256 bytes`) |
| VICTORY_PORT_CBV (+_PLACE, _CARD) | not set (off) | renderer port 5: shaders read constants as raw bytes; table CBVs of title memory read in place / in the card copy | once; PLACE and CARD toggled |
| VICTORY_PORT_CONSTANTS | 0 | renderer port 1: the title's constants heap in place | once |
| VICTORY_CARD_STEPS | 2 | 1: constant fills on the card; 2: and buffer copies | once |
| VICTORY_FILL_BATCH | 1 | card steps' fills and copies coalesced and gathered | asked_for |
| VICTORY_SLOT_BATCH | 1 | slots of fills made in one go, one retirement | toggled_off |
| VICTORY_PLACED_ORDER | not set (on) | a placed copy only blocks card steps that stand behind it | toggled |
| VICTORY_COPIES_IN_PLACE | not set (on) | title buffer copies done on the card at their place | once |
| VICTORY_PLACED_FORWARD | not set (off) | fills behind a placed copy read the copy's source | toggled_off |
| VICTORY_RESULTS_RING | 1 (code default off) | results of the card compare go round their area | toggled_off |
| VICTORY_WIDE_FILLS | not set (on) | fills done on several threads | toggled |
| VICTORY_PIPELINE_SAMPLER_TABLE, VICTORY_SAMPLER_TAIL, VICTORY_SAMPLER_SUBRUN | 1, 1024, 1 | static samplers as a table in a tail of the bound sampler heap (part 08) | once |
| VICTORY_SAMPLER_MODES_FULL | 1 | console address modes 7 and 8 as MIRROR_ONCE | asked_for |
| VICTORY_RTV_STRIDE_128 | not set (112) | stride of render target views; 112 is the console's | asked_for |
| VICTORY_UPLOAD_LOW | not set (on) | list upload memory placed in [4 GiB, 2^37) so address reads work | once |
| VICTORY_SWEEP_SLOT_SHOWN | not set (off) | the sweep also lets go of what free dynamic slots show | once |
| VICTORY_LT_VIEW_CACHE | not set (off) | per-thread cache of the views a record names | asked_for |
| VICTORY_DIRECT_IDENTITY | not set (off) | With direct copy batching, resolves bounded chunks of exact producer identities under one registry read; duplicate identities reuse the resolved view. No registry guard survives recording. | once |
| VICTORY_DIRECT_RING_READY | not set (off) | With direct readiness slots, staged entry-once and exact thin-list observations, omits an entire repeated read-only direct-plan walk on an exact ring/heap/epoch/plan receipt. The previous complete observation remains verified at submission; partial, indexed, mutable and non-ring paths retain their normal work. | once |
| VICTORY_FRESH_RING_KEYS | not set (off) | List-local bounded index of exact producer ring allocation to existing fresh-table key; complete readiness and CBV write receipt required to omit the repeated hash/record pass. Original submission verification remains. | once |
| VICTORY_NATIVE_DRAW | not set (off) | native draw path; adds words to the record (not covered here) | once |

## 7. Invariants and races

- A shader may pick any slot by a computed index, and nothing on the CPU sees that read. So every title slot must show the right view whether or not a draw read it. This is why buffer and texture slots are not left null for ever: the buffer pass, the texture pass, `make_waiting` and the "left to the draws" grace all exist (`HostHeap::buffers`, `textures`). docs/field-notes.md says: never null a shown slot (its section on texture copies shown by slots).
- A host resource shown by a slot is kept alive by the slot (`kept`). A freed resource read there is a page fault. A dynamic slot is made by the list that takes it and given back once the list's submissions have run (`tables_done`); the resource it showed stays held until some later list takes the slot (`let_go_free_slots` only with `VICTORY_SWEEP_SLOT_SHOWN` or `VICTORY_SWEEP_SLOT_BUFFERS`, the second on in the launcher). A slot the sweep is letting go is marked as taken meanwhile, so the lock slots are taken under is not held while its descriptor is made (`VICTORY_SWEEP_SLOT_CLAIM`, on).
- A list that runs again after its slots were given back reads slots others may have taken. `E-GPU-DRAW-LIST-RAN-AGAIN-AFTER` says it once. The code calls it a known shortcut.
- A record read at translation is not final until the title has submitted the list. `VICTORY_THIN_VERIFY` reads the records again at the submission and translates anew if one changed; a recording is done only after that (02, 05).
- The records round of a submission must be complete before the lists that read its slots run. The submitting thread waits, or the queue waits on `ROUNDS_FENCE`. If signalling that fence fails the process aborts (`round_over`).
- A record the title writes for a submission after it has submitted it is left to the next round (doc of `heap_sync_first`).
- The title gives a view slot back with no fence and its pool hands the last freed out first, so a slot can be written anew while lists in the air name it. `VICTORY_SLOT_DEFER=1` (off, `title_races.rs`) holds the push back 3 frames and the submissions begun by then.
- A table's constant bytes must be those the title had at the table's place among the list's writes, not those at the end of recording. `CBV_SNAPSHOTS` and `Deferred::written` enforce it; without it, bytes lay in scratch memory of the part before a cut that another list may own once that part has run (docs/findings.md, "The flicker and the frame, 30/11": six GPU cases failed before, pass now, `draw/cbv_tests.rs`).
- The constant bytes are read when the fill runs at submission. The title's ring must not be overwritten before then. Port 5 states the same assumption for reading in place ("The title writes its constants into a ring it waits on its fences for").
- Scratch chunks are pooled. A chunk given back must not be freed while a slot still shows it; that was a page fault in session n02 (doc of `constant_at`), and why `VICTORY_SLOT_HOLDS` exists.
- Views table growth must be bounded: before views without a resource were named whole, 2,450,139 entries and 1,047 MB after four minutes (run 65 in the `Views` doc), and 16.7 GB after 70 minutes before the cap (doc of `ownerless_cap`). A record naming an entry freed under the cap reads as stale, which is a null slot.
- Sampler tables: a draw whose stage needs a block that does not fit the tail is dropped and counted (`sampler_refused`).
- PLACED_FORWARD and RESULTS_RING raised the rate of the flicker when on with EARLY_SIGNAL: docs/findings.md, "1/12, morning: what made one frame in four long, and what is left" (fct2: on/off per 1,000 frames 10.4 / 3.8 and 11.2 / 3.6). That was before `THIN_VERIFY`: with it on, the two without `EARLY_SIGNAL` and `MARKS` showed no vanishing (fr1, 0 of 4,749 frames); the launcher has `RESULTS_RING` on since 5/12 and `PLACED_FORWARD` off. The cause found there is a landing that writes an earlier flight's results over ring memory the title gave to a new frame; `WC_NO_BACK` took the added flicker away (wcn1-1201-1256). That is part 06's subject; this part only supplies the fills the flights race with.
- Known data race that is accepted: `VICTORY_MADE_SPREAD` flipped inside a run lets two threads hold different locks for one slot for an instant; the doc says such a run is for measuring only. `VICTORY_HEAP_KEEP_FREE` cannot flip live because a heap's slots live in one kind of store.
- The show-late paths exist because of faults: a device loss about every 16 minutes (a page fault inside a texture made in the same tenth of a second) fixed, not proven, by `VICTORY_SHOW_AFTER` (docs/findings.md, "Faults found, and what they were"); the Belobug reports behind `VICTORY_SHOW_NEW_LATER` are in its doc comment.
- The ring of tables of `VICTORY_NATIVE_R2=2` (`victory_core::r2gap`, the front of the title's R2) is memory added to R2, never chunks taken from it: before the title sizes its graphics block its configured chunk count is raised by the ring's chunks, and it is put back once the records are built, those of the ring marked taken. The title splits that count over its recording threads and counts on getting every chunk of it: lists are recorded in parallel and submitted in order, so a count larger than the chunks there are is a deadlock (all held by later lists, the first one sleeping for one), not a stall. All three hooks or no heap (`r2gap::set_hooked`). The title's view heap is longer by the ring's slots; they lie past the host's cap, as the chunks' did.
- Heap size: a title slot at or past the host heap's count reads the null slot; `E-GPU-DESCRIPTOR-HOST-TITLE-SLOT-PAST-HOST` warns the first time a draw reaches one.
- Dynamic slots ran out at 2^16, 2^17 and 2^18 in the world (doc of `DYNAMIC` and `dynamic_slots`). A table with no slots means a dropped draw, a visible hole.
- docs/tried.md has the switches that did not pay (`DESCRIPTOR_FAST`, `TABLES_FAST`, `TABLE_REST`, `LISTED_LEAN`, `HOLD_LATE`, `REST_LEAN` and others under "Draws and tables"). Read it before adding a cache of descriptors. docs/findings.md, "Measured and not worth it", has port 5's card variant (`PORT_CBV_CARD`: +0.55 ms median, 10 pairs better of 36, run nv6).

## 8. How to look at it

Log lines (grep the words):
- `descriptor records the title copied into its heap as bytes`: the records thread, per frame: changed pages, slots looked at, mirrored, left to draws, ms, ms waited for. Only printed while pages changed.
- `the heaps' records read where they are` (with `VICTORY_SYNC_IN_PLACE`).
- `raw twins of buffer views made per frame`.
- `dynamic descriptor slots since the last line`: printed only when a table had to settle, wait or was refused.
- `renderer port 2 (VICTORY_PORT_DESCRIPTORS=1) per frame` and `renderer port 5 (VICTORY_PORT_CBV=1) per frame`.
- `constant buffers read in host copies in the card's memory per frame` (port 5 card).
- `steps done on the card instead of waiting for flights`, `fills batched per frame`, `submissions refused by the card's steps` (id `E-GPU-HOST-CARD-STEPS-SUBMISSIONS-REFUSED-CARD-S`).
- `slots shown after their texture's upload` (SHOW_AFTER).
- In `ab` builds: `tables made … slots … named` (zero without `VICTORY_LT_CENSUS=1`), `tables made again for a write over their constants`, `tables made from an earlier one's descriptors`, `fills that read a copy at its place from its source (VICTORY_PLACED_FORWARD)`.
- In diagnostics builds: `scratch census per frame` (MB in upload memory and in card memory), and the memory line with the views table's counts (`views_kept`).
- Warnings and ids: `E-GPU-DESCRIPTOR-HOST-FREE-DYNAMIC-DESCRIPTOR-SLOTS` (once), `E-GPU-DRAW-FRESH-DESCRIPTOR-TABLE-EXCEEDS`, `E-GPU-DRAW-TABLE-ENTRY-WITHOUT-VIEW`, `E-GPU-DESCRIPTOR-HOST-TITLE-SLOT-PAST-HOST`, `E-DESC-VIEW-HEAP-CAPPED`, `E-GPU-DRAW-LIST-RAN-AGAIN-AFTER`, `E-GPU-DESCRIPTOR-HEAPS-RECORDS-FENCE-COULD` (then abort), `E-GPU-DESCRIPTOR-FENCE-HEAPS-RECORDS-THEY`, `E-GPU-HOST-CARD-TOLD-WAIT-HEAPS`.
- Timeline spans (docs/measuring.md has the timeline): `the heaps' records, for a submission`, `the heaps' records, early`, `the heaps' records: the marks taken (renderer port 2)`, `steps on the card: the slots`.

Probes and switches to compare:
- A/B in one run: `VICTORY_AB=2,VICTORY_TABLE_LEAN,…` in an `ab` build (build with `--features ab` or `diagnostics`; check the exe holds the string "A/B phase", docs/measuring.md). Toggled switches flip, plain env reads do not.
- `VICTORY_HEAP_SYNC=0` shows what the raw writes carry (the title's tables stay null or stale). `all` shows what leaving them to the draws saves.
- `VICTORY_DESCRIPTOR_FAST` and `VICTORY_HEAP_KEEP_FREE` were never measured in the game (docs/field-notes.md lists them as "not run in the game").
- The address book of slots for crash reports: `descriptor/host.rs::slot_story`, `describe_slots`, `shown_bytes`, `near_heaps` (called by `book.rs` and `host.rs` when a loss is reported; inferred caller roles).
- Replay (docs/replay.md): `replay/record.rs` records the descriptor heaps (slots and what they hold) with a frame, so a change that only the card sees can be tried there. A change to the records thread, to the fills' CPU copy or to the title's own writes needs the game.

Tests that cover it (existing; run only those the change touches):
- `descriptor.rs` tests: records copied as bytes made at next sync, ownerless cap, constant views fit their records, placed views share resources, views die with their resource, the card waits for the heaps' round, three RTV copies.
- `descriptor/host.rs` tests (many; GPU needed for some): dynamic slots are held until released and given back only to the heap that took them, free-slot look, copy runs split at gaps, a slot shows what stands for its new texture, raw twins show the view's bytes, an oversized CBV leaves the device alive, the texture queue's orders and flips (`bake_flip_tests`).
- `draw/tables_bench.rs` (ignored; `scripts/lab/listbench.py`): what a list thread pays for a frame's tables
  ([findings-list-cpu](../findings-list-cpu-2026-12-22.md)).
- `draw/cbv_tests.rs`: real `State::tables` path with a GPU: the constant bytes of a table that the list wrote over between readers, and across a cut.
- `port_cbv.rs`: alignment of raw views. `host/refresh_tests.rs`, `host/tests.rs` may touch fills and steps (inferred from names; not read).

## 9. Costs

Measured, each from the run named in docs/findings.md (all RTX 4070 SUPER, the street save):
- Raw records before the "left to the draws" change: 60,000 to 210,000 records a frame, 120 to 600 ms of thread time a frame (doc of `copied_waits`); "descriptor records left to the draws (280 to about 124 ms)" in docs/field-notes.md, "Wins that held".
- Round of the records thread: 13 ms a frame of the submitting thread when done in front, 230 pages and 470,000 slots in 30 submissions (play-1125-0203, doc of `sync_aside`). With `SYNC_IN_PLACE`: the page copy and compare were 7.4 and 5.3 ms a frame of six threads for 35 MB (heapsync-ab1).
- `VICTORY_HEAPS_ON_CARD`: -1.10 ms median, -0.90 p90, 34 of 45 pairs (nv6); on.
- `VICTORY_LIST_HOLDS`, `TABLE_ENTRY_ONCE`, `TABLE_NAMED`: -0.6, -0.6, -0.4 ms; -16, -9, -7 ms of list-thread CPU (docs/findings.md, "FPS at dusk, 29/11"; runs s2, v1). `READY_VIEWS`: -4 ms of CPU a frame (launcher comment; no run named).
- `VICTORY_TABLE_LEAN`: -0.21 ms (fb1), +0.16 (es7), list CPU -2.6 and -2.2 ms. Marginal.
- `VICTORY_TABLE_REST`: -0.13 with 0 hits and +5.9 ms CPU (ag1); -0.05 (fb1); +0.41 (cpuf2). Does not work; off.
- `VICTORY_CBV_SNAPSHOTS`: +0.05 ms (44 and 48 pairs). A correctness switch.
- `VICTORY_SCRATCH_BAR_MB=1024`: 3.1 GB less PC memory, no paging (docs/tried.md); the doc says 280 MB a frame were read over the bus at 89 W of 220 W (m5-1129-1426).
- `VICTORY_FILL_BATCH`: -0.28 ms, p90 -0.7 (launcher comment, gp1). `VICTORY_CARD_STEPS`: the waits it removes were 25-30 ms of a 105 ms frame in the world (run record-1, doc of `stage`).
- `VICTORY_PLACED_FORWARD`: mean -0.70 ms, p90 -3.87 (g5fwd, 77 phases), with RESULTS_RING p95 31.17 to 25.00 (measured 1/12 with `EARLY_SIGNAL` and `MARKS` on). `PLACED_FORWARD` is off; `RESULTS_RING` is on in the launcher (tried.md, 5/12).
- `VICTORY_PORT_CBV_CARD`: +0.55 ms median (nv6), off.
- Dynamic slots: no ms measured. Counts: up to 16,000 tables a frame in the opening cutscene, 27,000 to 35,000 in the bigger places (docs in `dynamic_slots`).
- Not measured: `DESCRIPTOR_FAST`, `HEAP_KEEP_FREE` (not run in the game), the ring search cost per table beyond the 0.33 ms per refused table with 131,072 slots (doc of `too_long`, run 45), the host heap's memory placement, and the CPU shadow `copied`'s size.
