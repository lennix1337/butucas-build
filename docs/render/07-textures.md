# 07 - Textures, residency, pools and streaming

Part of the map of how one frame of the title is rendered by this layer. Read
the others by file name: 01-frame-and-threads.md, 02-recording.md,
03-descriptors-and-constants.md, 04-memory-copies.md, 05-submission.md,
06-landing.md, 08-pipelines-and-shaders.md, 09-present-indirect-rt.md,
10-tools-and-debugging.md. Everything below was checked against the code on
branch claude/fps30-integ; what is inferred says so. Run names are those the
code comments and docs/findings.md give. Paths are under crates/victory-gpu/src
unless a crate is named. Nothing of the game is in this file.

## 1. What it is for

The console title fills its textures itself, in console memory, in the
console's tiled layout. A PC card cannot sample that. This part makes a host
copy of each such texture on the card, keeps it up to date with the bytes the
title wrote (find the change, detile into a linear staging buffer, copy to the
card), decides how many copies fit in the card's memory and the PC's, and
lets go of what nothing names any more. It also runs the opposite way for a
few textures the card writes and the title's CPU reads (texback.rs).

Three kinds of texture meet here. Textures the title fills ("title fills",
`resource.rs::fills`: no render target, depth or unordered-access flag) get a
host copy built from title memory. Textures the host writes (targets, depth,
unordered access) are not uploaded; their contents exist on the card only.
Views the title placed in the memory of a texture the host writes, in another
format, are filled by a card-side copy (`texture.rs::alias`).

## 2. Where it sits

Input, from the recording (list) threads (see 02-recording.md,
03-descriptors-and-constants.md):

- `draw.rs::readable_now` (a draw or dispatch reads a texture through a table
  or root view) calls `texture.rs::alias` or `texture.rs::upload_from`.
- `list.rs` copy commands call `texture.rs::upload` for a source the title
  fills, and `texture.rs::zeros` for a destination the title copies into.
- The texture pass `draw.rs::State::heap_textures` serves textures picked by
  index (bindless): once a frame at the first draw with a view heap set, again
  before a bake draw (`State::early_textures`, `State::bring_bake_sources`,
  `State::flush_for_bake`).
- The title creating a texture: `resource.rs::hosted_as` makes the host copy
  on first use (`resource.rs::host_texture_as` -> `pool/mod.rs::texture`).
- DirectStorage and the title's own writes land in title memory first
  (victory-hle `modules/dstorage.rs::into_destination`, see section 4).

Output, to the submission (05-submission.md):

- `host/deferred_work.rs::HostList::defer_texture` / `defer_prelude_upload` queue a
  `Step::Texture` for the list. At submission `Staging::refresh` runs
  (`host/refresh.rs` batches, `wide_refreshes`), then
  `host/deferred_work.rs::HostList::prelude_uploads` -> `PreludeUpload::finish_refresh` ->
  `PreludeUpload::record` puts the staging -> card copy in the list's prelude.
- A first upload may instead go on a copy queue of its own:
  `texture/ahead.rs::take` -> `send` -> worker `copy`.
- Card -> title for texback: `host/texture_states.rs::HostList::textures_back` ->
  `texback.rs::record`; after the list ran `host/read_backs.rs::read_backs` ->
  `texback.rs::land` (06-landing.md).
- Sweep: `host/retire_queue.rs::sweep` (once a second, submitting thread) calls
  `residency.rs::refresh`, `pool/mod.rs::room`, `texture.rs::let_go_idle`,
  `resource.rs::let_go_idle`.

## 3. Threads

| Thread | What it runs here | Locks / waits |
|---|---|---|
| title list threads (recording) | `readable_now`, `upload_from`, `alias`, `heap_textures` (the pass runs on a thread that records the frame) | `STAGING` is a sharded RwLock: read by every texture view of every draw, written when a buffer is made or let go. `HostList::first_use` once-per-list keys. Making a staging buffer takes the `STAGING` write lock, then the pool lock (`pool/mod.rs::staging`) |
| submitting thread (victory-submit) | the `Step::Texture` refresh (alone, or fanned out as wide jobs), `finish_refresh`, `PreludeUpload::record`, the once-a-second sweep, `texback::land_pending` | each `Staging.last` mutex (one refresh per buffer); the title-memory mapping lock (`watch/mapping.rs::title_memory_reading`, `..._now`). A refresh may stand there while the runtime remaps title memory (`REFRESH_WAITS`) |
| wide refresh jobs | `Staging::refresh` through `host/refresh.rs::execute_refresh_batch` | same as above; the caller waits for them |
| "textures read ahead 0/1" (up to 4 with `VICTORY_TEXTURE_READ_PARALLEL`) | `ahead.rs::read_worker` -> `Staging::refresh_soon` (`VICTORY_TEXTURE_READ_AHEAD`) | `last` of one buffer; leaves a buffer a submission already tried or, in parallel mode, is busy |
| "uploads ahead 0/1" | `ahead.rs::Worker::work`: refresh, record, execute on a copy queue, wait the fence, then `finish` | queue and `ON_THEIR_WAY` mutexes, `LANDED` condvar. `PENDING` and a reserved entry are published under the same mutex; `claim` waits for job publication/cancel, and `listed` / `drain` wait until the copy fence and callbacks complete. A 1/2 s delay warns but must not allow a competing upload or bake to proceed |
| "victory-blocks-ahead" | makes empty pool blocks ahead (`pool/mod.rs::nudge_blocks`) | pool mutex per kind, short |
| "victory-mip-maker" | optional `VICTORY_MIPS_MAKE_AHEAD=1`: create mip textures in existing pool holes before demand | bounded weak-reference queue; per-texture creation lock, 256 textures / 64 MiB early budget; demand fallback unchanged |
| landing / relay thread | `texback::land` and `land_pending` after a list ran | `watch::title_memory_reading` (waits for a remap unless `VICTORY_REMAP_LAND_LATER`), `TICKETS` |
| "victory-bury" | drops what `host/retire_queue.rs::bury` hands over | nothing waits for it |
| DirectStorage workers (victory-hle) | read, inflate, BCPack-decode, write the destination in title memory | none of ours, but they tell the write watch |

Who waits for whom, in short: a list waits for its own staging buffer only
through the submission's refresh; the submission waits for refreshes; a
refresh waits for the mapping lock unless `VICTORY_TEXTURE_NO_WAIT` is on
(launcher: on). The title's CopyPageMappings holds the same lock for writing
(docs/findings.md, "Title's CopyPageMappings / XMemMapPhysicalPages against the
landing (A2, 28/11)").

## 4. Data

### 4.1 Where the bytes are, hop by hop (a streamed title texture)

1. Title memory: console tiled layout, PC memory the title (or DirectStorage)
   writes. Not ours to move; we only read it. Pages may be unmapped, views
   may be "soft" (`VICTORY_SOFT_VIEWS`, books only: read through the copy).
2. DirectStorage: `modules/dstorage.rs::into_destination` writes the destination, then
   tells the watch (`victory_gpu::kernel_writing` before,
   `kernel_will_write` or `title_memory_written` after) so a texture looked
   at in between is not trusted. The decode goes straight to title memory
   (or through one buffer when a destination crosses a section border,
   `VICTORY_SECTION_MB`).
   `modules/dstorage/destinations.rs` indexes every accepted address-range
   read, including requests not submitted yet, until the write finishes or
   the queue cancels an unstarted read. A source that reuses the same range
   keeps a separate count, so `destination_in_flight` cannot report the
   memory free while another read may still write it. This lookup happens
   under the storage scheduler lock and protects the pager's mapping decisions.
3. Our PC copy: the staging buffer (`texture.rs::Staging`), a mapped upload
   piece cut from an 8 MiB block (`pool/mod.rs::staging`) or a buffer of its
   own (`Host::upload_buffer`). It holds the host texture's subresources
   linear, row pitch as `GetCopyableFootprints` says. One detiling pass
   writes it (`Staging::detile`). The read into it has an extra hop in three
   cases: the write-watch path, the partly mapped path and the no-wait path
   read title memory first into a thread-local buffer (`with_read`,
   `host::copy_mapped` or `host::read_into`); the plain path reads the
   mapped memory in place (`from_raw_parts`) and detiles from it.
4. The card: the host texture (default heap, `resource.rs::HostTexture.texture`),
   in a 64 MiB block of ours (`pool/mod.rs::texture`, placed) or committed.
   `CopyTextureRegion` from the staging buffer, one per subresource
   (`PreludeUpload::record`, `record_upload`, `ahead.rs::Job::record`).
5. Movie planes (`Staging::movie_plane`: 2D, one level, R8) do not use the
   staging buffer for the copy: `HostList::plane_upload` gives the list an
   upload chunk, filled by a `Step::Plane` (`fill_plane`), kept until the
   list's fence.
6. Alias copy: card texture -> a card buffer (`Host::uav_buffer_queued`, inferred
   to be card memory) -> view texture, all on the card, no CPU hop.
7. Texback: card texture -> read-back heap buffer -> CPU tiles it into title
   memory (`texback.rs::land_texels`: reads the whole allocation, tiles the
   subresources into it, writes it back with `host::copy_mapped`).

Hops per change of one texture: title memory -> staging (+ the thread-local
copy in three paths) -> card. The bus is crossed once by the copy.
`shortcut` (stated in texture.rs's header): a change detiles the whole
texture, not the pages written; only textures read through descriptor tables
or the pass are brought up to date; plane 0 only, depth and stencil planes are
not uploaded.

### 4.2 Main structs

`texture.rs::Staging` (one per title texture with a pending or recent upload;
in the `STAGING` map keyed by the title resource address):

- `buffer`, `base`, `_piece`, `data`: the upload buffer or block piece and its mapping;
  the piece goes back to the pool when the `Staging` drops.
- `footprints`, `rows`, `format`, `layout`, `widen`: the host texture's subresource layout, the
  console layout used to detile, and the stand-in width (`VICTORY_CONSOLE_FORMATS`).
- `first`, `level0`, `mips`, `read`, `memory`: first title level read, the level the host copy
  begins at (`HostTexture.base`), mips per slice, bytes and address of title memory read.
- `serial`, `holds`: which host copy it uploads into, and `(first level, digest)` of what
  the last submitted upload put there; `texture.rs::unchanged` reads it.
- `last: Mutex<Last>`: `hash`, `asked` (write-watch number), `partial`, `hot_until`, `looked`,
  `tried`. Everything written into `data` is under this lock.
- `dirty` / `uploaded`: detiled since a list last uploaded / a list uploaded at all;
  `claim_upload` swaps both. `once`: made by the pass for one upload. `exact`: a bake.
- `used`, `expected`, `on_demand`, `detiled`, `judged`, `waiting`, `unzeroed`: idle clock, mapped
  bytes at upload, levels on demand state, `VICTORY_STAGING_NO_ZERO` state.

`resource.rs::HostTexture` (the card copy; made by `hosted_as`): `texture`,
`state`, `bytes`, `filled` (counted in `KINDS`), `tiled` (levels on demand),
`base`, `serial`, `grown` (replaced a copy with fewer levels), `holds`,
`ahead` (0 none, 1 pending, 2 done, 3 listed in a list: who made its first
upload), `written` + `copied_from` (stamps for `VICTORY_COPY_SKIP`).

`pool/mod.rs` statics: `TEXTURES` (heaps of 64 MiB for host textures), `STAGING`
(blocks for passing staging) and `STAGING_LASTING` (blocks for staging that
stays with its texture, `VICTORY_STAGING_APART`), `MAPPED`, `CARD`, `BAR` (title
buffer copies, see 04-memory-copies.md), `PLACED` (texture -> block, for
emptiest-first sweeping), `HELD`, `RECENT` (textures made in the last second,
`pool::fresh`), `UNSEEN` (made while earlier submissions may still run,
`pool::begun_before`).

`pool/allocator.rs`: `Pool<B>` of `Block<B>` (`free: Ranges`, `held`, `used_to`,
`made`). `BLOCK` = 64 MiB; pieces over half a block are not pooled (a whole
block with blocks made ahead). Host textures use blocks of 32 MiB when the
card's budget is under 10 GiB (`pool::texture_block_bytes`,
`VICTORY_TEXTURE_BLOCK_MB=32|64`); counts of texture blocks are in 64 MiB units
and scaled. A piece given back is free once its submission boundary is buried
(`after <= buried`); age alone (`REST` = 2500 ms) frees it only for staging and
failed creations tagged `ONLY_REST`, or while submissions have stalled: none
begun for 5 s (2.5 s under pressure), none running or queued
(`pool::fence_floor`). `VICTORY_POOL_FENCE_STRICT=0` is the rule before 19/12,
where 2.5 s freed any piece: at under about 26 submissions a second that came
before the bury lag, the only cover of lists recorded and not yet sent.
Best fit: the ripe block whose smallest fitting range is smallest, then the
fullest. `again` says the byte range was used before.
`pool/reclaim.rs`: a fake COM object attached as private data to a placed
texture; its last Release gives the piece back (`pool/mod.rs::release_piece`).
The hook is armed only after registration succeeds. On failure, the unpublished
resource is dropped before its piece is returned through the normal retirement
path; no piece remains pinned solely because registration failed.

`texback.rs`: `Target` (host copy, layout, ticket) -> `Back` (read-back buffer,
footprints, ticket); `Ticket` (title allocation range + valid flag) is
invalidated by release, replacement or remap (`released`, `replaced`,
`remapped`); `LATER` (texels kept when a landing cannot take the mapping lock).

`residency.rs`: `PRESSURED` (hysteresis: enters at physical <= 3 GiB or commit
<= 4 GiB, leaves at physical >= 5 GiB and commit >= 6 GiB), `HEADROOM`
(min of free physical and free commit), `RETRY_UPLOAD_AT` (500 ms backoff after
E_OUTOFMEMORY), `AVAILABLE_COMMIT` (sampled at most every 32 ms).

### 4.3 Budgets

- Card: `Host::video_memory` gives `[budget, used, ..]`. `resource.rs::room`
  allows new host copies below a floor (`texture_floor_bytes`: up to 2 GiB,
  at most a quarter of the budget) and then while
  `used - texture_room() + kept(budget) < room_line(budget)`. `kept` adds what
  is reserved but not made: card copies of title buffers, windows, render
  targets (`targets_room_kept`: 3,072 MB, 15 % of the budget on a card under
  10 GiB) and the by-address arena. `room_line` is 90 % of the budget (launcher:
  80 %). `blocks_room` is the same test for making a new 64 MiB block.
- The title's own: a pool budget it sets at start (6,236 MB on Series X, 3,977 on S), with mip levels picked against
  what is free in it and low-priority ones lowered when short (that the list lowered is the texture streamer's is an
  inference): not a cache size we may lower (docs/findings-session-growth-2026-12-22.md). The pager's line says used and
  budget; used less its `MB handed out` is the mip levels at the console's sizes.
- PC: `residency.rs` admission. `admit_texture_pass`: commit >= 512 MiB (256 for a
  bake). `allow_staging_growth`: commit >= 1 GiB (256 for a bake), for new
  upload blocks of speculative work. `critical_commit`: < 1.5 GiB or a recent
  E_OUTOFMEMORY. `prefetch_limit` caps the pass's bytes: 16 MiB critical,
  64 MiB pressured or (limited RAM and live staging >= 1 GiB).
  `limited_host_ram` is total physical <= 32 GiB (true on the dev PC, inferred:
  docs/findings.md says "this PC").
- Per frame: `draw.rs::staging_budget_per_frame` 96 MiB (budget <= 6 GiB), 192,
  256 (> 12 GiB), 384 (>= 20 GiB); at most 128 MiB on limited RAM; x3 bytes and
  time when 1,024 or more slots are due (`VICTORY_TEXTURE_CATCHUP`); the pass
  stops at 250 ms (`VICTORY_TEXTURE_STAGE_MS`).
- Idle times. Host copies: `host/keep_policy.rs::vram_keep_for`: none go below 82 % of the
  budget (88 % on a card over 12 GiB and not pressured), then those idle 5 s go
  down to 78 % (85 %), over 90 % (95 %) those idle 1.5 s. Staging buffers:
  `host/keep_policy.rs::ram_idle_ms`: 300 s with >= 12 GiB free and not limited RAM, else
  10 s / 5 s (< 4 GiB) / 2 s (< 2 GiB). Both also need 4 frames idle.
- Retirement lag: `host/retire_queue.rs::bury_lag`, 64 submissions (16 on limited RAM).

### 4.3b Card-only mip levels (`mips.rs`, `texevents.rs`), explicitly gated

The `victory-gpu` module's own switch defaults **off** when no launcher
configures it. However, since the 5 December player-defaults change
(`da1d5d26`), `apps/victory/play-defaults.txt` **requests**
`VICTORY_STREAM_PAGER=1`; `Play-VIctory.cmd` applies that to unset
variables, while the other launchers can override it. A request does not
prove activation: `apps/victory/src/run.rs::stream_hooks` validates the
pager and all required mip hooks/title facts before arming the layer;
refusal leaves the title's original streaming path intact and warns.
Do not infer which path ran from a WARN-only log's silence. The reported
blocky-fog/black-skin incident of 4 December **predates** this 5 December
default and cannot be attributed to the new default without proof of an
explicit earlier override or a defective resource writer.

With `VICTORY_STREAM_PAGER=1` (ported from the fork CNF-Larp) the title's mip
streaming gets handles (bit 62) where it asked the pager for ranges: a read lands in a
transient buffer of `mips.rs` (`victory-hle` `dstorage`: `destination` at the
enqueue, `landed` before the status entry), is detiled into upload memory and
copied into a host texture cut from the pool (`texheap.rs`), ahead of the next
submission (`host/mips_queue.rs`, the first list of the submission). Bytes:
disk -> transient buffer -> upload memory -> card, once each; title memory never
holds them. A slot of a handle shows the handle's texture once the submission its
copy went ahead of has finished, the one before it until then
(`texevents::lookup`); the slots are made again by the drain (`texevents::due`).
Kept textures (`mips::Store`) stay on the card while the budget allows
(`cardmem`). The front end (`apps/victory/src/mips.rs`) replaces 15 of the
title's functions, the 8 CPU view fills and 2 calls of the colour ramp whole, at
the places of the title's facts (`mips.*`), all or none; then it arms the layer.
A loaded texture (a resource's, placed with its bytes) is held under a handle of
its own (`mips::hand_out_loaded`): detiled at the place, uploaded at the next
drain, its title pages given back to the system when the place ends (the loader's
placement hook, `victory_loader::on_placed`). A resource object at such a handle
(`resource.rs` `at_handle`) has no memory; its host copy is the handle's texture,
which rests in shader-read and copy-source states between lists
(`HostTexture::rest`, `HostList::own_back`). The title's CPU readers of loaded
texels get plain images: from upload memory until the drain's submission has
finished, then read back from the card (`Host::read_now`). The pager and these
replacements go in as one unit, all or none (`run.rs` `stream_hooks`): the
replaced pager init builds neither the node table nor the page pool of the title's
block allocator, which the title's mip functions take from and give back to past
the replaced map functions. Every other user of that state was traced in the
title's code to these replacements, or to a test that stays false with them (no
pool view, no span of pool pages). Refused and said (`E-GPU-MIPS-REFUSED`), the
pager with it, without the placement hook, with a fact missing or bytes that
differ; with it off nothing here runs. Interplay: `VICTORY_PIECES` (geometry)
needs the pager and is independent otherwise;
`VICTORY_COPYBACK` has nothing to copy back for a handle's texture, which no
shader writes. Not run in the game yet.

### 4.4 Levels on demand (tiles.rs), off in the launcher

`VICTORY_LEVELS_ON_DEMAND=1` makes a title-placed 2D texture of
`VICTORY_LEVELS_MIN_KB` or more, not all mapped or not all its own, a reserved
texture, and gives tiles to a level in a submission-time step of the list that
writes it whole. The launcher sets 0: interiors lit by bounce light came out dark
(Play-VIctory.cmd comment, runs 1128-0220 and 1128-0237).
With it off the code in `upload_from` (`on_demand`, `waiting`), `card_writes` and
`Staging::held_levels` does nothing.

## 5. Step by step

### 5.1 A title texture sampled by a draw (the table path)

1. The recording thread prepares a draw; `draw.rs::readable` (memoised per list
   in `READY_VIEWS`) -> `readable_now`. For an SRV of a title texture:
   `resource::alias_of` finds a host-written twin in the same memory -> step 2;
   else `texture::upload_from(list, texture, first_level)`.
2. `texture::alias`: an R9G9B9E5 view of an R32_UINT texture has a host copy that is
   R32_UINT and castable to the view's format (`resource::cast_texture`,
   `VICTORY_ALIAS_CAST`), so one `CopyResource` brings it up to date. Any other pair, or
   a card without relaxed casts, gets or makes a `Through` buffer (layouts of both formats per
   level and layer, at most 54 parts, `ALIAS_PARTS`). With `VICTORY_COPY_SKIP` the
   copy is deferred to the list's prelude (`defer_alias`, `AliasCopy::due`, left
   out if neither texture's stamp changed); else it records transitions and
   `record_alias_copy` in the list. It returns false if the layouts do not
   fit; the caller then fills the view from title memory.
3. `upload_from`: return if the host wrote the texture (`HOST_WRITTEN`; the host's
   contents win, a `shortcut`). Once per list and first level
   (`upload_key`). `resource::host_copy` makes the host copy if needed
   (`hosted_as`). `ahead::listed` waits for an upload ahead on its way.
4. `texture.rs::staging`: find the `Staging` (shared lock; same serial and
   `first` <= wanted level) or make one: `texture_layout` (refuse XOR modes and
   unknown formats, one `once!` warning each), `GetCopyableFootprints`,
   `pool::staging` (zero-fill unless `VICTORY_STAGING_NO_ZERO` and the detiling
   covers every byte, `detile_covers`). Growth is refused on
   `residency::upload_refused` or, for speculative pass work,
   `allow_staging_growth` is false (`note_staging_deferred`: the slot stays due).
5. Decide how the upload goes: movie plane (4.1 hop 5); or with
   `prelude_uploads` (default on) `defer_prelude_upload` (decided at submission);
   or, if already uploaded and not dirty, only `defer_texture` (check at
   submission); or `record_upload` into this list now plus `defer_host` steps
   that set `uploaded`/`dirty` and call `note_held`.
6. At submission (`HostList::run_deferred`): each `Step::Texture` is refreshed:
   `Staging::refresh` -> `refresh_locked` (5.3).
7. `HostList::prelude_uploads`: `batch.refresh_textures`, then
   `PreludeUpload::finish_refresh` -> `claim_upload`: if due, zero any unwritten
   piece, note a grown host copy (`levels_changed_after`), give levels tiles
   (on demand) or `note_held`. `PreludeUpload::record` writes one
   `CopyTextureRegion` per footprint into the prelude. The host texture is left
   in COPY_DEST; the list's state tracking moves it on.

### 5.2 A texture picked by index (the bindless pass)

`draw.rs::State::heap_textures` (off with `VICTORY_HEAP_TEXTURES=0`):

1. Budget: bytes per frame, time span, catch-up, `prefetch_limit` (not for a bake
   pass or an explicit `VICTORY_TEXTURE_STAGE_MB`).
2. `resource::room` and `blocks_room` (asked again every 32 MiB uploaded). No
   room: `E-DRAW-TEX-NO-CARD-ROOM` on the first pass and then every 30 s, with the count of passes without room since
   the start and the card's use, budget and the PC's shared memory in use; new textures are held back for about
   four seconds (`Told::Held`), but a texture already on the card is still
   brought up to date (`E-GPU-DRAW-TEXTURE-ALREADY-CARD-BROUGHT`).
3. Due slots come from the texture queue (`HostHeap::texture_slots_due_known`,
   newest write first; the queue is in descriptor/host.rs, see
   03-descriptors-and-constants.md). With `VICTORY_TEXTURE_FIRST_UPLOAD` and
   room on the card, slots never uploaded are served before looks at already
   uploaded ones. When the card is full, rechecks take priority so host copies
   already resident can be brought up to date without allocating new VRAM.
4. Per slot: `admit_texture_pass`; view and resource; skip textures the host
   writes (`title_written`); `texture::unchanged` compares the host copy's digest
   with the memory's (no staging made: counted `HEAP_TEXTURES_SAME`).
5. Else, for a texture made in the last second (`pool::fresh`) and
   `VICTORY_SHOW_AFTER`: `ahead::take` claims it for the copy queue
   (`ahead::claim` refuses: pressure, more than 96 MiB (32 on limited RAM)
   already on its way, flags, state not common, grown, tiled, already held,
   written by the host, aliased). New job -> `host.texture_slot_show_ahead` and
   `ahead::send`. The slot shows the texture after the copy ran
   (`ahead::finish` -> `descriptor::host::flip_now`).
   The claim's `PENDING` state has a matching reservation in `ON_THEIR_WAY`
   before other threads may observe it; failure to construct staging cancels
   the reservation and leaves the list responsible. A second claim cannot
   mistake an unpublished job for a finished one, and `drain` checks the
   registry under its mutex rather than relying on a possibly stale count.
6. Else the pass sets `PICKING` and calls `readable` -> `upload_from` as in 5.1, so
   the upload is recorded into the pass's list. A staging made now is
   `once`: after the upload `texture::unstage` removes it from the map; with
   `VICTORY_TEXTURE_READ_AHEAD` it is queued for the read-ahead threads
   (`ahead::read_soon`, at most 64 MB queued).
7. The slot is told back (`Told::Recheck`, with a print of the memory:
   `texture::print`, from the write watch journal when `VICTORY_TEX_TOLD` and the
   texture is 64 KiB or more, else a 16 KiB window hash). A partly mapped texture
   is looked at again 1, 2, 4, ... frames later.

### 5.3 The refresh of one staging buffer (`Staging::refresh_locked`)

1. `once` buffer already filled and not exact: return 0.
2. Not `once`: `watch::writes(start, end, guarded=false)`. If no page was
   written since `last.asked`: return 0. If written: read through the copy
   (`copy_mapped`) and detile. (This is the write-watched memory path.)
3. View memory (no write watch): with `VICTORY_TEXTURE_GUARD`, ask with guards.
   Unwritten and not on its hash turn (every 8th frame by address) and not hot
   (first 64 frames, or after a change the guard missed): return 0. With
   `VICTORY_TEXTURE_LOOK_ONCE` a second look in the same frame returns 0.
4. Take the mapping lock: `title_memory_reading_now` with
   `VICTORY_TEXTURE_NO_WAIT`; on failure `refresh_unlocked` reads through the
   kernel (`host::read_into`), fails if a page is away, and then leaves the
   buffer (or fills it from the pages there, `fill`, `VICTORY_TEXTURE_FILL`).
   Exact refreshes (bakes) try `refresh_exact_unlocked` first
   (`VICTORY_EXACT_NO_WAIT`), else wait.
5. Not all mapped (`committed`): partly mapped; read at most every 30 frames
   (`shortcut`), through the copy (unmapped pages read as zeros), hash, skip
   all-zero, detile.
6. All mapped: digest in place (or through the copy if `VICTORY_TEXTURE_COPY` or
   soft views), compare with `last.hash`, detile if different.
7. `Staging::detile`: sets `dirty`; per subresource `layout.detile`; zero-fills
   levels that are not the title's (levels on demand); `keyicons::detiled` on
   subresource 0. On a detile error: warn `E-GPU-TEXTURE-TEXTURE-DETILED`.

### 5.4 Making and releasing the host copy

1. `resource.rs::hosted_as` (first use): `base_level` (held levels), reserved
   texture if levels on demand, else `host_texture` -> `pool::texture` when
   the texture is filled by the title, 1 sample, no clear value, no XOR layout.
   Otherwise a committed resource (not resident, then `host::resident` and
   `host::mapped`).
2. `pool/mod.rs::texture`: small alignment (4 KiB) for small textures
   (`VICTORY_POOL_SMALL`); `GetResourceAllocationInfo`; `Pool::take_ripe` (best fit
   in a ripe block, else the oldest unripe one, else a new block if `grow`);
   `CreatePlacedResource`; `reclaim::attach`; `made_now` (RECENT, UNSEEN).
   By default, `VICTORY_TEXTURE_RECENT_SHARDS` shards the one-second recent-pointer
   queue into 32 locks; every pointer's maker and readers use the same shard.
   The separate UNSEEN submission fence check is unchanged.
   With `only_holes` (no room for a block) a texture with no fitting free range
   is not made (`no_hole`), the slot is held back.
3. Release by the title: `resource.rs` `Drop for Resource` -> `texback::released`,
   removes it from the table, `host::retire` of the host copy and twin (dropped
   when every submission running or queued has finished plus the bury lag),
   `texture::forget` (staging, HOST_WRITTEN, THROUGH).
4. Idle host copies: `resource::let_go_idle` (once a second): only copies held
   by nothing else (`Arc` count 1, COM count 1), idle for the sweep's ms and 4
   frames, never one the host copied into. With a byte limit, emptiest block
   first (`pool::blocks_held`) so blocks empty. `texture::unstage` first.
   With ample room only 8,192 textures are looked at per second.
   By default, `VICTORY_TEXTURE_RETIRE_UNLOCKED` retains the detached owners until the
   texture registry lock is released, then retires the copies in sweep order.
   The staging sweep likewise detaches its idle entries and clean upload
   buffers under lock, then drops them in traversal order outside the lock.
   Eligibility and host fence retirement are unchanged. Both switches are
   on by default at the owner's request; set either to 0 to restore its
   previous path. Neither has a gameplay measurement yet.
5. The piece goes back via `reclaim`: rests until buried (staging: 2.5 s). Empty blocks
   beyond `SPARES` (2, or 64 while the card is under its eviction line,
   `pool::room`) are let go. At a known local or shared video-memory budget
   limit, or critical host commit pressure, all empty blocks are released
   and speculative ahead allocations stop. A demand allocation can still
   reuse a retired piece before trimming. Under ordinary host pressure, the
   two existing texture spares may stay, but neither inline nor background
   ahead growth creates additional speculative blocks; demand growth retains
   its normal size and age rules. No retirement condition changes.
   `VICTORY_POOL_MAPPED_PRESSURE_ZERO=1` additionally keeps no wholly empty
   PC-mapped copy blocks during mild host pressure, both on allocation and
   sweep. It does not change the staging pool's warm spare or GPU/BAR pools.

### 5.5 Texback (card writes, title reads)

1. A dispatch writes a title texture of a wanted kind (default kinds are four
   water formats, `VICTORY_TEXTURE_BACK`): `HostList::texture_written` makes a
   `Target` (no mapping lock with `VICTORY_TARGET_NO_MAPPING`; refuses layouts
   that cannot be tiled, `E-GPU-TEXBACK-TEXTURE-READBACKS-SKIPPED-LAYOUT`).
2. List close: `textures_back` -> `texback::record` copies every subresource to a
   read-back buffer (`Host::read_back_kept`, pooled with `VICTORY_READBACK_POOL`).
3. After the list ran: `read_backs` -> `texback::land`: tile into the title
   allocation if the ticket is still valid. If the mapping is changing and
   `VICTORY_REMAP_LAND_LATER` is on, keep the texels (`hold`, at most 256) and land
   them at the next landing that can take the lock without waiting.

## 6. Switches

Launcher column is Play-VIctory.cmd as it is today (it calls scripts/tudo.cmd
first when VICTORY_TUDO=1; tudo sets before the launcher, so tudo wins).
"once" = read once (OnceLock). `toggled!` = on unless 0, `toggled_off!` = off
unless set and not 0, `asked_for!` = off unless 1; all three flip live under
`VICTORY_AB` in a diagnostics or ab build only (docs/measuring.md).

| Name | Launcher | What it changes | Read |
|---|---|---|---|
| VICTORY_TEXTURE_NO_WAIT | 1 | refresh does not wait for the mapping lock; reads through the kernel | once, off unless 1 |
| VICTORY_TEXTURE_FILL | not set (on) | with NO_WAIT, a never-filled staging buffer takes the pages there; 0 leaves it empty | once, on unless 0 |
| VICTORY_EXACT_NO_WAIT | not set (on) | bakes read whole through the kernel instead of waiting | once, on unless 0 |
| VICTORY_TEXTURE_GUARD | not set (on) | guard pages instead of hashing at every check | once, on unless 0 |
| VICTORY_TEXTURE_HOT | not set (on) | hash every check for 64 frames after a change the guard missed | once, on unless 0 |
| VICTORY_TEXTURE_LOOK_ONCE | 1 | a second blind look in a frame returns 0 | once, off unless 1 |
| VICTORY_TEXTURE_COPY | not set (off) | read through the kernel's copy, not in place | once, off unless 1 |
| VICTORY_TEXTURE_READ_AHEAD | 1 | two threads read pass-staged buffers before submission | once, off unless 1 |
| VICTORY_TEXTURE_READ_PARALLEL | 1 (player trial) | 1–4 read-ahead workers; 64 MiB bound on queued and active jobs, skipping busy staging locks without changing submission refresh | once, off unless 1 |
| VICTORY_TEXTURE_READ_CAP | 1 (code default off) | retain up to 2 MiB of small read scratch per thread; larger reads use a transient full-size buffer without displacing the small cache | toggled_off! |
| VICTORY_TEXTURE_ONCE | not set (on) | a pass-staged buffer is filled without asking watch and guards | once, on unless 0 |
| VICTORY_TEXTURE_SAME | not set (on) | `unchanged` look before uploading | once, on unless 0 |
| VICTORY_TEXTURE_FAST_SAME | not set (on) | hash in place for `unchanged` / fingerprint | toggled! (live under AB) |
| VICTORY_TEX_TOLD | not in the launcher; tudo.cmd sets 1; code default on | looks at big textures by the watch journal, not by reading 48 KiB | toggled! |
| VICTORY_STAGED_ASK_ALL / MAPPED_BY_VIEWS / MAPPED_BY_PAGE / COMMITTED_QUERY | not set | how mapped bytes are asked (views first by default; 1 for the others) | once |
| VICTORY_PRELUDE_UPLOADS | not set (on) | upload decided at submission, copy in the prelude | once, on unless 0 |
| VICTORY_UPLOAD_AHEAD | 1 | first upload of a fresh texture on a copy queue | once; `ab::pick` live in ab builds |
| VICTORY_SHOW_AFTER | 1 | a slot shows a new texture after its upload ran (needed by upload ahead) | once, off unless set and not 0 |
| VICTORY_HEAP_TEXTURES | not set (on) | the whole pass for textures picked by index | once, on unless 0 |
| VICTORY_TEXTURE_STAGE_MB / _MS | not set | per-frame byte budget (default by card) / span (250 ms) | once |
| VICTORY_TEXTURE_CATCHUP | not set (on) | x3 bytes and time with 1,024+ due slots | once, on unless 0 |
| VICTORY_TEXTURE_FIRST_UPLOAD | 1 | never-uploaded slots before re-looks while the card has room; rechecks first if full | asked_for! |
| VICTORY_HELD_LEVELS | not set (on) | read and upload from the first level a view shows | once, on unless 0 (and tiles off) |
| VICTORY_STAGING_NO_ZERO | 1 | pieces handed out without zero-fill when detiling covers them | once, off unless 1 |
| VICTORY_TEXTURE_MACRO_WALK | not set (off) | thin non-XOR full-width macro blocks with proven four-row cache-line strips; original walk for other layouts, tails and edges | once, on only at 1 |
| VICTORY_STAGING_APART | not set (on) | staging that stays with its texture in blocks of its own | toggled! |
| VICTORY_STAGING_BLOCK_MB | not set (8) | staging block size, power of two 1..64 | once |
| VICTORY_TEXTURE_POOL | not set (on) | pooled textures and staging; 0 = committed resources | toggled! |
| VICTORY_TEXTURE_RECENT_SHARDS | not set (on) | 32 recent-texture queues, exact pointer and expiry checks | once, off at 0 |
| VICTORY_TEXTURE_RETIRE_UNLOCKED | not set (on) | release detached idle texture/staging owners outside registry locks | once, off at 0 |
| VICTORY_MIPS_KEPT_CAP / VICTORY_KEPT_MIPS_MB | 1 / not set (code default off) | cap only idle mip entries at every keep; explicit MiB override or target/24 clamped to 128–512 MiB; zero override drains idle entries | once |
| VICTORY_MIPS_GOING_FIFO | 1 (code default off) | prune logical retirement bytes in FIFO order after the same submission and frame gates; no change to physical retirement | fixed for process; not a live AB switch |
| VICTORY_MIPS_TRIM_ONCE | 1 (code default off) | skip redundant submission-side store trims in a title frame; keep still trims; disabled for the rolling unsent reaper | asked_for! (live under AB) |
| VICTORY_MIPS_BC_BASE | 1 (code default off) | on hosts needing block-aligned BC bases, use the smallest exact compatible 2D/array shape without changing the held title level | fixed for process; not a live AB switch |
| VICTORY_MIPS_OVERBUDGET_DRAIN | 1 (code default off) | bounded extra idle eviction on known over-budget usage after ordinary reserve policy; count already retiring bytes; no live texture changes | asked_for! (live under AB; cache residency carries over) |
| VICTORY_UPLOAD_SINGLEFLIGHT | 1 (code default off) | serialize 32 MiB upload arena misses, recheck before creation, avoid redundant concurrent arenas; diagnostics count wait and avoided creations | asked_for! (live under AB; in-flight misses can cross phase boundaries) |
| VICTORY_MIPS_STAGING_POOL | not set (off) | experimental: mip upload cuts up to 8 MiB use existing transient staging pool if available; old arena fallback, independent CPU and GPU range ownership, fence-qualified unsent reaper | fixed for process; no measured gameplay benefit yet |
| VICTORY_MIPS_SINGLE_DETILE | not set (off) | exact CPU-readable unshifted 2D mip zero: one tight detile supplies the CPU image and a linear active-row copy into the pitched upload; padding, remaining levels, refusal fallback and publication order preserved | toggled_off! |
| VICTORY_SPARSE_SPARE_TRIM | 1 (code default off) | drop the entirely free 128 MiB sparse tile heap under local VRAM pressure on the existing pool sweep | asked_for! (live under AB; residency carries over) |
| VICTORY_RESIDENCY_PRIORITY | not set (off) | WDDM eviction hints on committed textures and physical buffer heaps; sampled textures keep normal priority | once |
| VICTORY_POOL_SMALL | not set (on) | 4 KiB placement of small textures | once; `ab::pick` |
| VICTORY_RIPE_BLOCKS | not set (12) | blocks made ahead, capped by SPARES | once |
| VICTORY_TEXTURE_VIRGIN_LEAN | off | on hosts with at most 32 GiB, cap the ahead target at four; sweep only never-cut cold blocks above that target, leaving used blocks on the normal policy | once |
| VICTORY_BLOCKS_AHEAD | 2 | worker keeps empty blocks (buffer pools; the texture pool only with WAIT_RESIDENT=2) | once |
| VICTORY_BUFFER_POOL | 1 | pooled title-memory copies (04-memory-copies.md) | toggled_off! |
| VICTORY_BAR_POOL | 1 | BAR pool | asked_for! |
| VICTORY_POOL_RELOCATE | not set (off) | remake textures out of blocks under N % full | once |
| VICTORY_WAIT_RESIDENT | 0 (tudo.cmd would set 2) | 1 waits MakeResident + mapping copy; 0 no wait; 2 waits only where a slot can show it | once |
| VICTORY_KEEP_FREED | not set (on) | keep empty blocks, windows and staging while there is room | once, on unless 0 |
| VICTORY_SWEEP / VICTORY_TEXTURE_SWEEP | not set (on) | the once-a-second sweep / the host copy sweep; TEXTURE_SWEEP=whole looks at all each time | once |
| VICTORY_TEXTURE_KEEP | not set (on) | 0 = old 5 s rule, 1 = old rule with two longer times | once |
| VICTORY_SWEEP_SLOT_CLAIM | not set (on) | the sweep's look at free dynamic slots marks the ones it lets go as taken and holds the allocation lock for the bits alone; 0: held over each 2,048 slots looked at | toggled! |
| VICTORY_SWEEP_SPREAD / SWEEP_SLOT_SHOWN | not set (off) | spread the six sweep parts; let go of free dynamic slots' textures | toggled_off! / once |
| VICTORY_SWEEP_WORKER | not set (off) | the whole once-a-second sweep on the `victory-sweep` thread, off the submitting thread (`host/sweep_worker.rs`) | toggled_off! |
| VICTORY_BURY_LAG | not set (64, 16 limited RAM) | submissions to wait after the last that could read | once |
| VICTORY_RETIRE_BATCH / LT_RETIRE_COARSE | 1 / not set | batch the retirements of descriptor slots | toggled_off! / asked_for! |
| VICTORY_TEXTURE_ROOM_PERCENT | 80 (code default 90) | the card line for new host copies and blocks | once |
| VICTORY_ROOM_LINE | not set | 1 = line is budget less 768 MiB or 5 % (ignored if ROOM_PERCENT is set) | once |
| VICTORY_TEXTURE_BUDGET_MB | not set | limit on host copy bytes instead of the budget | once |
| VICTORY_CARD_ROOM_FOR_TARGETS_MB / _SETTLE_MS | not set (3,072; 0) | room kept for render targets / give it up when they settle | once |
| VICTORY_SMALL_CARD | not set (on) | reserves as shares on cards under 10 GiB | once |
| VICTORY_TEXTURE_BACK | not set (four water kinds) | kinds copied back; 0 = none; `WxHfFORMAT` list | once |
| VICTORY_READBACK_POOL | 1 | pool the read-back buffers | once |
| VICTORY_REMAP_LAND_LATER | 1 | texback keeps texels while title memory is remapping | asked_for! |
| VICTORY_TARGET_NO_MAPPING | 1 | no mapping lock when making a texback target | toggled_off! |
| VICTORY_ALIAS_COPY | not set (all levels and layers) | 0 none, 1 only one level and one layer | once |
| VICTORY_ALIAS_CAST | not set; **on in code**, off while `VICTORY_RECORD` is set | 0: every alias copy goes through a buffer | once |
| VICTORY_COPY_SKIP | not set; **on in code** | leave out alias and twin copies when unwritten | once, on unless 0 |
| VICTORY_STALL_LOG | not set | times each alias or twin copy call | asked_for! |
| VICTORY_LEVELS_ON_DEMAND / _MIN_KB / TEXTURE_MAX_DIM | 0 / 256 / not set | levels on demand (tiles.rs); level cap in texels | once |
| VICTORY_CONSOLE_FORMATS | not in the launcher; tudo sets 1; code default on | console-only formats in a wider stand-in | once, on unless 0 |
| VICTORY_FIRST_SEND_AHEAD / _MB | 1 / 1024 | make the first send's upload memory ahead (title buffer sends, not textures) | once |
| VICTORY_FORCE_PRESSURE | not set | ab builds: act as under pressure | asked_for! |
| VICTORY_POOL_MAPPED_PRESSURE_ZERO | 1 (code default off) | release completely empty PC-mapped copy blocks during host pressure | asked_for! |
| VICTORY_DSTORAGE_STAGING_MB / IO / PRIORITY / HALF / LOG / STATS / TRACE | not set | DirectStorage queue size, file reads, worker priority, logs (victory-hle) | once |
| VICTORY_SECTION_MB | 16 | section border for in-place destination writes | once |

## 7. Invariants and races

1. **A texture is read by shaders only after its bytes are on the card.** The
   upload is recorded before the sampling draw in the same list or its prelude;
   a slot made for a new texture shows it late (`VICTORY_SHOW_AFTER`:
   `neutral()` stand-in until the copy ran) so lists already sent do not read a
   page of a texture made that same millisecond. Pooled textures made while
   earlier submissions run are hidden by `pool::begun_before` (needs
   `VICTORY_SHOW_NEW_LATER`). Why: every device loss with the pool in the
   Belobug report (runs n08, n11, n15, steps-ab2, start-3) was a page fault at the
   first byte of such a texture (comments in `pool/mod.rs`).
2. **The upload is decided after the refresh** (`VICTORY_PRELUDE_UPLOADS`). Before,
   a change found at submission uploaded one list late: video ring buffers
   showed an old picture, streamed textures a frame late. Bakes and movie
   planes keep the old way. Fix cited at `texture.rs::prelude_uploads`.
3. **Writes into `data` are under `Staging.last`.** The zero-fill at record time
   takes the same lock (`zero_if_unwritten`); `finish_refresh` does it first so
   `record` does not make the submitting thread wait for `last` with the list's
   states lock held.
4. **A piece handed out unzeroed must be fully detiled or zero-filled before any
   copy reads it** (`VICTORY_STAGING_NO_ZERO`, `detile_covers`, `unzeroed`).
   If not, the card gets another texture's texels.
5. **A mapped page must stay mapped during an in-place read.** Hence the mapping
   lock, held until the read ends (`title_memory_reading`). Runs 71 and 74 lost
   pages between asking and reading. With NO_WAIT the fallback is a kernel read
   that fails instead of returning something else.
6. **A host copy goes only when nothing names it.** `let_go_idle` requires
   `Arc::strong_count == 1` and COM count 1: no list, no descriptor slot. A shown
   slot is never nulled (docs/field-notes.md: 9,228 of 9,392 live copies were
   shown by a slot, they cannot be moved; "Never null a shown slot").
   `host_resource` hands the texture out without holding it: only the idle time
   protects a thread that asked and has not yet recorded (`shortcut` stated in
   `resource.rs::let_go_idle`).
7. **Objects let go wait for the card.** `host::retire` holds an object until the
   submissions running or queued have finished, plus `bury_lag` (about two
   frames). Pool pieces rest until `buried` (staging: 2.5 s). The device losses of
   2026-11-25 were reads in memory given back seconds before
   (`host/keep_policy.rs::keep_freed`).
8. **Staging and host copies belong to one serial.** A new host copy (grown, or
   made again after a sweep) has a new `serial`; a `Staging` of another serial
   is not reused (`staging` checks).
9. **A texture the host wrote is never refilled from title memory**
   (`HOST_WRITTEN`, `upload_from` returns). Known fault: a view placed in the
   memory of such a texture, in another format, reads title memory the copy
   never reached; `placed_in_host_written` warns
   (`E-GPU-TEXTURE-HERO-LEAD-PLACED-TEXTURE`, at most 200). `alias` is the fix for
   the format pairs it knows.
10. **Pass and bake.** A bake draw (one-shot decoration compositor) samples its
    inputs at once and cannot retry; so its sources are uploaded whatever the
    room (`bring_bake_sources`, `VICTORY_BAKE_SOURCES`), uploads ahead are drained
    first (`ahead::drain`), and its staging is `exact`. A bake of a
    `neutral()` stand-in is permanent in a ped texture (comment at
    `is_bake_draw`). The upload list goes to the queue ahead of the bake's list
    and is waited for only where a slot it publishes shows something else, a source
    of the bake has a flip still waiting, or a view is to be made again
    (`execute_unwaited`; always with a compute queue): the card reads a descriptor
    when it runs, so a list in the air would read the new texture before the
    upload behind it. With `VICTORY_BAKE_WAIT_SOURCES=1` (off) only the bake's
    own sources count and the other slots are shown when the upload has run.
    Each upload in the air keeps its own list, and one is made when none is free (`VICTORY_BAKE_LISTS_GROW`, on; 0:
    8 at most, and with all of them in the air the line is waited for).
11. **Partly mapped textures are stale for up to 30 frames** (`shortcut`) when read
    from the table path; the pass looks again at 1, 2, 4, ... frames. A guarded
    texture written through another view of its pages is found by the hash within
    8 frames (immediately for a hot one). fx-flicker run 1441: a video ring of
    three textures cycled old pictures every 8 frames before `VICTORY_TEXTURE_HOT`.
12. **Known risks in the switches that are on.**
    - `VICTORY_TEXTURE_LOOK_ONCE=1`: a texture written by a way the guard cannot
      see between two samplings in one frame shows the older bytes to the
      later one (`texture.rs::look_once` comment).
    - `VICTORY_TEXTURE_NO_WAIT=1`: a texture that arrives while the runtime is
      remapping may show a frame late; a kernel read costs 0.6 ms/MB against 0.3.
    - `VICTORY_WAIT_RESIDENT=0`: no wait for residency or mapping. The device
      losses of 2026-11-25 (run n08) were this wait missing; the launcher keeps 0
      from the freeze runs of 28/11 (docs/findings.md, "VICTORY_WAIT_RESIDENT=0").
      Those runs are single runs; the note says "not proven".
    - `VICTORY_COPY_SKIP`: see section 10, item 1.
13. **Texback tickets.** A ticket is valid until the allocation is released,
    replaced or remapped (`released`, `replaced`, `remapped`); landing checks it
    under the `TICKETS` lock. A title read between the copy and the landing sees
    the frame before (stated `shortcut`). Textures of the wanted kinds the title
    never reads are copied back too (about 1 MB per such list).
14. **Memory is part of the frame.** Under 3 GiB free the layer pages and
    freezes (AGENTS.md; `residency.rs` hysteresis). Staging is system memory the
    size of the texture; before the idle let-go 2,246 buffers and 2.1 GB were
    held at the end of run 24 (`texture.rs::let_go_idle` doc).

## 8. How to look at it

Log lines (grep the exact words; the log is in %LOCALAPPDATA%\victory\logs):

- `memory owners` (`E-GPU-MEMORY-OWNERS`, `host/owners.rs`, every build: every
  three minutes and at a severe drop): the card's use and budget by owner (for
  each pool of blocks its capacity and what its pieces hold: the difference is
  memory in use that nothing holds; for the heaps of reserved buffers, by heap
  size, their bytes and free bytes), the texture queue's line and what is
  reserved against it, commit, and the counts of textures, pipelines and
  objects. The first to read for a long session that grew.
- `texture refreshes per frame, all threads:` (ms waiting for the texture's
  own lock, the write watch, the mapping lock; needs >= 1 ms).
- `texture refreshes that did not wait for title memory to hold still` and
  `exact texture refreshes (uploads before a bake)`.
- `guarded textures read with no write told, per frame` (LOOK_ONCE).
- `textures uploaded ahead of the lists` (first, then every 5,000) and
  `texture uploads of the lists read ahead of their submission`.
- `staging pieces used before, in the last 5 seconds` (NO_ZERO).
- `host memory pressure: limiting texture prefetch and idle upload storage`
  (`E-RESIDENCY-HOST-PRESSURE`) and `host memory pressure cleared`.
- `new card memory waited for until it is mapped`, `new memory waited for` and, with
  mode 2, `new memory waits per frame (VICTORY_WAIT_RESIDENT=2)`.
- The frame-rate line has `textures {ms} ms {MB}` (the submitting thread's wall
  time for refreshes and their bytes).
- Diagnostics builds, the memory line group: `memory of textures:`,
  `memory in blocks (VICTORY_TEXTURE_POOL=0 turns them off)`, `holes in the blocks
  of textures`, `host copies the title fills, by what keeps the sweep from letting
  them go`, `card accounting: room` (`VICTORY_CARD_ACCOUNTING=1`), `sweep: {n}
  staging buffers of textures let go` (the trail), `textures cut from blocks made
  while lists ran that still run`.
- Texback: `textures of these kinds that shaders write are copied back`,
  `texture readback landed` (1st and every 128th),
  `skipping texture readbacks whose title allocation changed`.
- Warnings: `E-GPU-TEXTURE-TEXTURE-DETILED`, `E-GPU-POOL-BLOCK-TEXTURE-MEMORY`
  (and `-RESIDENT`), `E-GPU-RESOURCE-HOST-TEXTURE`,
  `E-GPU-RESOURCE-TEXTURE-BOUNDS` (invalid dimensions, mip count or host
  sample geometry; the description is refused before allocation),
  `E-GPU-TEXTURE-AHEAD-UPLOADS-AHEAD-DID-RUN`, `E-GPU-DRAW-TEX-NO-CARD-ROOM`,
  `E-GPU-POOL-PLACEMENT-INVALID` (diagnostics), `E-TEXBACK-NOT-TILED`. See
  docs/errors.md.

Probes and A/B: `VICTORY_AB=<seconds>,<switch>,...` flips `toggled!` /
`asked_for!` switches in an ab or diagnostics build (docs/measuring.md);
`VICTORY_STALL_LOG=1` for the alias/twin copies; `VICTORY_CARD_ACCOUNTING=1` for
who is on the card; `VICTORY_FREEZE_MS=55` and the `STANDING` line for long refresh
waits; `VICTORY_BENCH_FILE` for the cold-texture cost test. A `VICTORY_RECORD`
frame replays card-side passes (docs/replay.md); title-filled textures' bytes
are not part of it ("Not kept: contents of textures in memory the CPU sees"), so
the refresh and detile path needs the game (inferred from that sentence).

Tests that cover it (existing; some need a device and return early without one):
texture.rs (`alias_layout_tests`, `title_memory_tests`, `detile_covers_tests`,
`look_once_tests`, `prelude_upload_tests`, `allocation_costs` timing probes,
fast_same equality), texture/ahead.rs (queue bound, a placed texture filled ahead,
`drain`), pool/allocator.rs and pool/mod.rs (ranges, best fit, sparse block last,
placement, piece given back), residency.rs (reserves, hysteresis, limits), texback.rs
(untileable layouts, ticket invalidation). host/resident.rs has no test of its own.

## 9. Costs

Measured (run names from the code comments; not re-measured today):

- Refresh waiting for the mapping lock: runs 99-101 had frame lines with 300 ms
  to 3,708 ms of "textures", 1,345 of 1,381 ms and 3,630 of 3,708 ms of it that
  wait; the reason for `VICTORY_TEXTURE_NO_WAIT`. A kernel read costs about 0.6
  ms/MB, in place 0.3 (comments in `texture.rs`).
- The same on an ordinary frame: "textures" 0.9 of 24 ms; 9.75 of 390 ms while the
  world streamed in with ray tracing (logs of 2026-11-26).
- Exact refreshes in a cutscene second: 866 ms a frame, 808 waiting for the lock
  (diag run of 2026-11-26 15:58); the reason for `VICTORY_EXACT_NO_WAIT`.
- `VICTORY_TEXTURE_READ_AHEAD`: upper bound 12-20 ms a frame of the wide
  threads in ray-traced streaming, 1-5 ms without; submit-thread time, not frame
  time (`ahead.rs` comment). No A/B of the frame found in findings.md.
- `VICTORY_STAGING_NO_ZERO`: 46-75 MB a frame of upload memory written twice with
  the title's ray tracing while the world streams in; saves thread time, not frame
  time (`pool/mod.rs` comment). Not in findings.md.
- The ocean read-back (`texback`): landing held behind a remap froze the relay
  for 150-707 ms (docs/findings.md "Title's CopyPageMappings ... (A2, 28/11)",
  logs freeze-nowaitpresent-1128-1128-2011, freeze-async-1128-1128-1751);
  `VICTORY_REMAP_LAND_LATER` was added for it, "not run in the game" when written,
  and is now on in the launcher; its own effect is not measured.
- Alias and twin copies: 23-29 ms a frame of recording with copy skip off, 3.4-9
  with it on; but two of three runs with it had one 450-550 ms freeze
  (skip1-1128-0325, skip1c-1128-0347). The card side: alias copies of ours 0.24
  ms of the card's frame (findings, "The card and the memory, audited and cut").
- Pool: `VICTORY_BUFFER_POOL` loading freezes 11.3 -> 6.4 s, worst 5.4 -> 3.0 s
  (runs pool0/pool1), at about 1.5 GB of RAM (Play-VIctory.cmd comment).
  `VICTORY_WAIT_RESIDENT`: in upbase-1128-0432, 214,000 waits and 60.5 s in a 7
  minute run, the longest 636 ms (about 38,000 of them list uploads).
- Texture blocks hold holes: about 45 % early (2.1-2.4 of 5.1-5.8 GB), 13 % later
  (docs/tried.md: "texture block holes (13 %)" refuted as a lever).
- Idle texture let-go: 61,000 of them in the first 300 s of play-1125-0203 at
  78-80 % of the budget, 13,000 made and uploaded again; the reason for
  `VICTORY_TEXTURE_KEEP` (`host/keep_policy.rs::vram_keep` comment). 88,000 (31 GB) let go after
  5 s with 7 GB free in play-1125-0127, 24,700 made again.
- Not measured (no number found): the cost of `Staging::detile` per MB on the
  current build, of `pool::texture` per call, of the copy queue's latency beyond
  "ms from the asking until they were there" (printed by the uploads-ahead line),
  of `VICTORY_PRELUDE_UPLOADS`, `VICTORY_UPLOAD_AHEAD`, `VICTORY_TEX_TOLD` and
  `VICTORY_TEXTURE_FIRST_UPLOAD` on the frame.

## 10. Things that looked wrong or surprising (as of this reading)

1. `copyskip.rs::skip_on` is on unless `VICTORY_COPY_SKIP=0`, and no launcher
   sets it; docs/findings.md (2026-11-28) says it was left off until a freeze
   was explained, and the code comments describe `=1`.
2. `pool/mod.rs::blocks_ahead`: the launcher's `VICTORY_BLOCKS_AHEAD=2` comment says a
   worker makes blocks ahead, but the texture pool is stocked by the worker only
   with `VICTORY_WAIT_RESIDENT=2`; with the launcher's 0 the texture pool makes
   empty blocks inline in `take_ripe`.
3. `VICTORY_WAIT_RESIDENT=0` in the launcher: `host::resident` and `host::mapped`
   return at once, the mode the pool comments say was lost to device losses.
4. docs/bug-journal.md (2026-11-25, 15:45) says speculative staging is limited
   to 16 MiB (pressure) or 32 MiB (limited RAM); `residency.rs::prefetch_limit`
   gives 64 MiB for both and 16 MiB only for critical commit.
5. `VICTORY_TEXTURE_ROOM_PERCENT` is 80 in the launcher against 90 in the code and
   in the doc comments; `VICTORY_SHOW_AFTER` is on for any value but 0 (set to
   anything), unlike the other switches.

## 11. Hosted mip-handle Texture3D depth (2026-12-06)

`crates/victory-gpu/src/texevents.rs::make_shape` creates the host resource
description of the levels held by a streamed mip handle. Previously it used
`resource::placed_desc_from`, which rebases width, height and mip count but
does **not** rebase `depth_or_array_size`. That lower 16-bit field is depth
for `TEXTURE_3D`, but an array slice count for `TEXTURE_2D`.

For a 16x8x8 volume with five levels and `base=2`, the previous host shape
was 4x2x8 with three mips, although mip 2 and the title-side footprint
are 4x2x2. The fixed `make_shape` now shifts depth by `base` (minimum one)
**only** for `Dimension::Tex3d`, preserving the upper 16-bit mip count and
leaving the slice count of 2D arrays untouched. `Hosted::make` and its
`placed_host_texture` creation path use this same corrected description;
`mips.rs` computes copyable footprints from it.

The deterministic regression calls the actual `make_shape` production
function with an uncompressed 3D synthetic description, plus an 8-slice
2D-array control. The adjacent SRV tests also distinguish the installed
Windows SDK's `D3D12_SRV_DIMENSION_TEXTURE2DARRAY=5` (clamp word 9) from
`D3D12_SRV_DIMENSION_TEXTURE3D=8` (clamp word 6); `TEXTURE2D=4` uses word 7.
Five directed Rust tests and the whole workspace test suite passed on the
new source. This is a proven descriptor-geometry defect, **not** proof that
the fragmented fog observed on December 4 used a mip handle with `base>0`;
the defect and black skin at night both remain open for a real night-frame
producer/descriptor trace. No shader, effect, barrier, sync or quality cut
was made. `ResourceDesc::at_level` and `mips::shifted_layout` were not
modified because a reachable 3D runtime misuse there was not demonstrated.

## 12. Recovery after allocation and streaming failure (2026-12-07)

`heaps.rs::take` can retry growth after a temporary out-of-memory result;
existing free pieces are still available during the backoff. No heap is made or
released under the reserved buffers' lock (`sparse.rs::span`), and an emptied
one is released by `victory-bury`. The zero-spare
path of `pool/allocator.rs` chooses a usable retired block before trimming
other spare blocks. Neither change makes an unfinished allocation reusable.
Cancelled DirectStorage mip requests finish with failure outside the scheduler
lock. `mips.rs` counts failed upload allocations, failed detiling and missing
coverage separately, and keeps a previously complete published texture when
its replacement is incomplete. The next growth the title asks of that handle
reads the missing levels again with the new ones (`mips::set_levels` says where
its reads stop, and the front end's `commit_levels` reads down to there); the
layer makes no attempt of its own, so this adds no work per frame. Until then
the texture stays at its coarser levels: a title that asks for nothing more
gets no repair, and sustained memory exhaustion restores nothing. See the
long-session audit in `docs/findings.md`.

The D3D12 resource description 1 ABI uses a 64-byte stride with the mip
region at offset 52. Allocation queries walk this stride and resource
creation reads the common fields without importing padding into descriptor
keys. Console color format numbers remain distinct from host sampler-feedback
semantics. The optional texture scratch cap limits retained vector capacity,
not total process commit or GPU memory; repeated large reads may allocate again.

### Experimental streamed texture compaction (2026-12-08)

`VICTORY_MIPS_COMPACT=1` (off in the player) lets the pool sweep move a
complete, uniquely named BC 2D texture to a strictly fuller ripe existing
heap. The source and destination descriptions must agree; the move stays in
the normal mip copy/show path and its publication follows the existing fence.
No new heap, CPU reupload, partial mip set, separate compute tracking or
replay recording is allowed. One move of at most 8 MiB can be outstanding.
Reclaiming a whole heap still requires all its pieces to retire. See
`docs/larp-pr-ports-2026-12-08.md` for the limits and qualification status.

Levels of 16 MiB or more are detiled in row bands on up to three helper threads
for the whole process (`victory-formats` `Layout::walk_with`); the XOR swizzles,
the mip tails and `tile` stay serial. `VICTORY_DETILE_THREADS=0` turns it off.
The two colour-without-interface textures of frame generation (about 30 MB at
1440p, 66 MB at 4K) are retired after 30 s in which neither frame generation nor
XeSS asks for them; `VICTORY_HUDLESS_IDLE_RELEASE=0` keeps them.
