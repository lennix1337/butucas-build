# 04. Title memory and its host copies

Part of the map of how a frame of the title is rendered by this layer. Read
[01-frame-and-threads.md](01-frame-and-threads.md) first for the threads, and
[05-submission.md](05-submission.md) for the submission this part plugs into.
Other parts: [02-recording.md](02-recording.md),
[03-descriptors-and-constants.md](03-descriptors-and-constants.md),
[06-landing.md](06-landing.md), [07-textures.md](07-textures.md),
[08-pipelines-and-shaders.md](08-pipelines-and-shaders.md),
[09-present-indirect-rt.md](09-present-indirect-rt.md),
[10-tools-and-debugging.md](10-tools-and-debugging.md).

Everything here was checked in the code of branch claude/fps30-integ. A
statement marked "inferred" was not checked in a run or in a line of code.
Switch defaults are those of Play-VIctory.cmd (the launcher) and, where they
differ, of the code. Numbers are the ones findings.md holds, with the run
name; nothing is measured by this document.

## 1. What it is for

The title's buffers live in title memory, which the host card cannot read.
This part keeps, for every range a draw or dispatch may read, a host copy of
it, and brings that copy up to date from title memory before the submission
runs. It also finds what shaders wrote in a copy and puts it back into title
memory, because the title's CPU reads it.

The whole design answers one question: where are the bytes, and who moves
them. A byte of the title goes to the card only when the title (or we) wrote
it since the copy last took it, and only if a submission asks for that range.
Section 4 lists every hop.

`VICTORY_ASK_AHEAD_COVER=1` is a controlled candidate for reusing an
already successful asking: contiguous intervals from that same asking
may cover a request together. Intervals from distinct standings or epochs
are never combined. A hole still requires the ordinary path; this is not
a certificate that the backing is immutable or that a GPU write completed.

## 2. Where it sits

Input, from the recording stage ([02-recording.md](02-recording.md) and
[03-descriptors-and-constants.md](03-descriptors-and-constants.md)):

- `shadow/lookup.rs::find`, `find_any`, `peek`, `exact`, `by_address` find or make the
  host copy that holds a title address (all go through `shadow/lookup.rs::lookup` and
  `shadow/loose.rs::loose`).
- `shadow.rs::Shadow::refresh` (calls `host/deferred_work.rs::HostList::defer_refresh`) pushes
  a `Step::Refresh` on the list: bring this range up to date when the list is
  submitted. `host/sets.rs` pushes one `Step::RefreshSet` instead of one per
  copy for the by-address memory (`memory.rs::Memory::bring_up`).
- `shadow/copy_back.rs::Shadow::gpu_writes` (calls `host/deferred_work.rs::HostList::defer_gpu_write`)
  pushes a `Step::GpuWrite`: shaders of this list may write this range.
- The write watch is fed by the runtime (`victory-hle` xmem) through
  `watch/holes.rs::title_memory_allocated`, `watch/writing.rs::title_memory_written`,
  `watch/mapping.rs::title_memory_remapped`, `title_memory_unmapping`, `title_memory_freed`,
  `watch/writing.rs::writing`, `kernel_writing`.

Output, to the submission ([05-submission.md](05-submission.md)) and landing
([06-landing.md](06-landing.md)):

- `host/refresh.rs::Batch::refresh_front`, `Batch::flush`, `Batch::execute_refresh_batch`
  and `Batch::update` call `shadow/update.rs::Shadow::update`, which fills the copy.
- `host/deferred_work.rs::HostList::run_deferred` walks the steps; `Step::GpuWrite` calls
  `Shadow::writing` (declares the range and keeps its bytes before the run).
- `shadow/card_sent.rs::card_dirty` (called by `host/card_work.rs::card_taken`) hands the changed
  ranges of copies with a card side to `host/card_before.rs::Host::card_before`, which
  records the send and the compare.
- After the run: `Shadow::copy_back` (copies in PC memory, with
  `copy_back_done`) and `host/fetch_cache.rs::Host::card_back` with `Shadow::card_merge`
  (copies with a card side); with the relay on, the landing threads call
  `Shadow::land_card`, `land_back`, `relay_merge` ([06-landing.md](06-landing.md)).

## 3. Threads

| Thread | What it does here |
|---|---|
| title threads (many) | write title memory; a write to a guarded block faults into the vectored handler (`watch/install_hook.rs` `on_write`), which opens the block and notes it. They call the `watch/` `title_memory_*` notices (`holes.rs`, `writing.rs`, `mapping.rs`) from the runtime. They also make the copies (`lookup`) when the title records, on the recording threads of 02-recording.md. |
| `victory-submit` (the lane, `queue/behind.rs`) | prepares every submission: `host/submit.rs::Host::submit_cut` asks the watch, refreshes in front, runs the steps, takes snapshots, takes the card's dirty ranges. Also calls `shadow::next_frame` and `let_go_idle`. |
| `victory-wide-N` (`shadow/wide.rs::workers`) | the kept pool for `wide_each`, `wide_map`, `wide_run`: parallel refreshes, snapshots, compares (`find_all`), fills. The lane works too and waits at the join. |
| `victory-beside-N` (`host/beside.rs`) | fills and post-write refreshes handed over by the lane (off by default). |
| `victory-send` (`host/send_thread.rs`) | records the sends of changed ranges (`SENDS_BEHIND`, `CARD_BEHIND` are set by the launcher). See 05-submission.md. |
| landing threads (`land.rs` pools) | merge what the card wrote into title memory and the CPU side (`land_card`). They hold `merging` shared. |
| `victory-pretake` (`shadow/pretake.rs::pretake_per_frame`, called from `draw.rs` per frame) | first whole copy of a big copy while the title loads (launcher: `PRETAKE=1`). |
| `victory-dirty-pump` (`dirty.rs`) | write-behind pump. Off by default and not in the launcher. |
| front-ahead threads (`host/front_ahead.rs`) | refresh a span ahead of its submission. Off unless armed (inferred from `front_ahead::armed`). |

Locks (all poison-tolerant `unwrap_or_else(into_inner)`):

- `watch/journal.rs` journal `JOURNAL` (RwLock): notes of each page's last write,
  numbered by asking. `ASKING` (Mutex + Condvar): the ranges being asked now;
  `Asking::hold` makes a second asker of the same range wait and then read the
  journal. `GUARDS` (RwLock): which 64 KiB blocks are read-only by our hand.
  With `PORT_GUARD` it is taken shared and per-block claims order the changes.
- Per copy (`Shadow`): `copied` then `ranged` (nested); `pending` then
  `flights` (nested); `merging` (RwLock) is taken before `before`; `Card::dirty`
  then `Card::sent`. The lane takes `before` across a refresh's gaps with
  `SideHold` and then must not run another refresh's job from the shared queue
  (`SOLO`), or two copies' locks could cross.
- `nothing_new_with(wait=false)` only try-locks `copied` while the caller holds the
  journal (`watch::Look`): a refresh that waits for the journal and a look that
  waits for the copy stood for good once (`f1-1129` in a comment there).
- Global tables: `BUFFERS` (sharded RwLock, title buffers by (start, resource)),
  `LOOSE` (windows outside buffers), `EXACT` (views' own copies), `CARDED`,
  `CARDED_BY_ID`, `TOUCHED_IDS`, `PENDING_COPIES`, `OWED`.
- `VICTORY_SHADOW_DROP_UNLOCKED=1` (off) releases removed map owners
  after dropping the BUFFERS lock. Invalidation still occurs under the
  lock; list/slot owners and retirement fences are unchanged.
- `inplace::Views` records the title's physical-page aliases under its own
  RwLock. A single address is stored inline; multiple addresses keep their
  original order in a vector, which is dropped if only one remains. This
  changes metadata storage only, not mapping or guard lifetimes.

Who waits for whom:

- A refresh waits for another asker of the same pages (`Asking`), for the
  guards, and for `VirtualProtect` (the address space's lock).
- The lane waits at the join of `wide` for the slowest refresh job.
- `Shadow::writing` (the first declaration of shader writes of a copy) waits
  for the pump's or pretake's copy of that copy (`pumping` counter) when
  `dirty::armed()`, `pretake_on()` or front-ahead is armed. A wait of 20 ms or
  more warns once (id `E-GPU-SHADOW-DECLARATION-SHADER-WRITES-WAITED`).
- A title write to a block we made read-only waits for our handler. The
  handler gives write access back; `rest()` keeps a block open for 3 ms.

## 4. Data

### 4.1 The copy: `shadow.rs::Shadow`

One `Shadow` is a host copy of title memory `[start, start+len)` (a title
address inside it is the same offset in the copy: `Shadow::gpu`). Kinds:

| Kind | How made | Where shaders read it |
|---|---|---|
| title buffer copy | `lookup` for an address inside a registered buffer (`register`) | PC memory buffer, or the card side if `card` is set |
| window | `loose`/`new_window`: title memory outside buffers, 4 MiB cells (`WINDOW`), or a finer grid with `VICTORY_WINDOW_KB` (launcher 256) | same |
| exact view copy | `exact`: a buffer view whose bytes do not start on an element of its buffer's copy gets its own copy, 256-byte aligned (`bias`) | PC memory |
| by-address arena | `by_address`, `by_address_direct` for `memory.rs` (ray-tracing builder, raw 40-bit addresses) | card side |
| in place | `Shadow::placed` with `inplace.rs`: a buffer placed in a heap opened on title memory | the title's own bytes, nothing is copied (`place`) |
| mapped on the card | `wc_mapped_for`, `window_mapped_for`: card memory the CPU maps (resizable BAR) | card |

Fields that matter:

- `buffer` the D3D12 resource shaders see; `data` the CPU pointer of the copy
  (for a copy with a card side it maps the CPU side, `Card::staging`).
- `copied: Vec<u64>` per 64 KiB page, the asking number at which it was taken
  (0 = never). `ranged` two whole ranges and the asking they were taken at (a
  page held in part cannot say so in `copied`). `memo` the last range found
  unchanged and the asking it held at (`nothing_new_since`).
- `watched`: 0 unknown, 1 write-watched, `GUARDED` (3) view memory guarded by
  us, `NOT_WATCHED` (2) every refresh copies the whole range.
- `pending: Vec<(from,to)>` ranges shaders of submissions not yet landed may be
  writing; `flights: Flights` counts, per range, how many submissions declared
  it (a range stays closed until every one is done). `before` the snapshot of
  the copy's bytes before the run (only the declared ranges are set), for copies
  without a card side; `merging` an RwLock: shared while pieces land, alone while
  title bytes go in under shader writes (`merge_under_writes`).
- `card: Option<Card>`: `staging` (CPU side, PC memory, `None` for direct-dirty
  arenas), `before` (card-side twin of the bytes before the run, made when shader
  writes are first declared), `dirty` (offsets changed on the CPU side, not yet
  sent), `sent` (relay: offsets that went up, with the send number), `touched`.
- `written` shaders were ever declared to write it. `declared`, `pumping` guard
  the pump (3). `landings`/`landing` 4 KiB pages a landing put into title memory
  (`take_landed`). `changes_only` only dwords the title changed go up (arenas,
  `keep_stores`). `wc` write-combined title memory (unknown/no/yes). `taken`
  (`fresh.rs::Taken`) the last pass that took it. `hot`, `hot_pieces`, `lazy`
  per-window heat, per-piece write history, pieces left on the card.
- `id` a number no other copy had: the address of a copy is no name (a freed
  one's address may be reused). `dead` set by `unregister`.

### 4.2 Where the bytes are, hop by hop

Four places: title memory (T), the copy's CPU side in PC memory (C), an upload
or send memory of the submission (U), the card's memory (G).

1. Title writes T. (Not ours to move.)
2. A refresh reads T and writes C: `Shadow::copy`, `take_now`,
   `take_landed` all end in `host::copy_mapped` (a fault-safe copy; pages that
   are not there read as zeros). Mover: the lane or a `victory-wide` thread.
   Bytes: those of pages the write watch names, up to the 64 KiB page (or its
   4 KiB parts, section 5).
3. Copy without a card side: C is also what shaders read, over the bus (the
   buffer is in PC memory). Hop ends here.
4. Copy with a card side: `card_changed` notes the changed offsets in
   `Card::dirty`. Before the next submission `card_dirty` takes them,
   `send::take` (with `VICTORY_SEND_OWN`, on by default) copies them out of C
   into memory of the submission (U), and the card copies them into G
   (`Host::card_before`). Short runs go as offset/value pairs. Mover: the lane
   (or `victory-send`).
5. Shader writes: copy without card side: `writing` kept the bytes before in
   a pooled snapshot (PC memory); after the run `copy_back` compares copy and
   snapshot, reads T only where the GPU wrote, and `put_changed` writes the
   differing dwords into T. Copy with card side: a compare pass on the card
   (`card_before` records it) flags 64 KiB pieces whose hash differs from
   `Card::before`; `card_back` fetches only those pieces into a shared buffer;
   `card_merge` / `card_merge_relay` merge byte by byte into T and C, so a
   byte the card did not change keeps the title's value.
6. Nothing goes from T to G without passing C, except in-place copies, which
   skip C and G both (T is G's memory).

Rules that follow (also in AGENTS.md "Know your copies"): a byte goes up once
per change; data the card made stays on the card until a CPU read needs it
(lazy landing, section 6); an `in_place` copy does nothing in `update`,
`gpu_writes`, `writing` (they return at once).

Send uploads return to `host/send.rs::SPARE` only after their submission has run.
The first-send reservation normally stays outside `VICTORY_SEND_KEEP_MB` until
120 seconds after the last large send. Host memory pressure also removes that
protection: the largest idle uploads are then released until the existing cap
is met, preserving smaller reusable buffers. In-flight uploads and their bytes
are untouched. This may release the reserved 256 MiB on a limited host; it is
not a measured cure for paging, and a pool already within the cap keeps its memory.

A demand upload larger than `VICTORY_SEND_KEEP_MB` cannot survive that cap after
its submission returns. When no spare fits, such a buffer is sized to the next
64 KiB boundary, not the next power of two. Smaller demand buffers retain their
growth policy. The layout, bytes copied from C to U and then G, and the fence
that releases U are unchanged. A 713 MiB load therefore needs about 713 MiB of
capacity instead of 1 GiB; this is a capacity bound, not a measured frame-time gain.

### 4.3 The write watch: `watch.rs`

- Title GPU memory is reserved by xmem with `MEM_WRITE_WATCH`
  (`victory-hle` `xmem.rs`). `watch/asking.rs::kernel_written` asks `heapfeed::ask` (4.4),
  which calls `watch/asking.rs::kernel_written_raw`, `GetWriteWatch` with the reset flag, for everything but the
  fed regions of the graphics heap: it returns the 4 KiB pages written since
  the last asking and clears them. Because copies overlap, the answer is kept in
  the journal (`notes.rs::Notes`): per 64 KiB page the asking number that last
  found it written, plus a 16-bit mask of the written 4 KiB parts. `next_asking`
  numbers askings. A copy keeps, per page, the asking it took the page at; a
  page is stale when the journal's number is higher (`copy_stale`).
- `watch::writes(start, end, guarded)` is the question. Order inside
  `writes_in`: (a) answer from the journal if the range was asked ahead
  (`ask_ahead`, `ask_once`); (b) if guarded and the blocks are known clean by
  their bit (`PUBLISHED`), answer from the journal with a fresh number; (c) refuse
  at once if the memory is known view memory (`refused_as_view`, `VIEWS`);
  (d) hold the range (`Asking`), ask the kernel; (e) if the kernel refuses
  (view memory), `guard` the blocks; (f) note the pages in the journal.
  `VICTORY_WATCH_SCAN_REUSE=1` (player trial default on, raw run off) walks shard
  pieces without allocating an intermediate vector, uses boolean-only
  ahead queries and reuses bounded answer storage per refresh worker. It
  does not extend journal coverage or suppress any handler access. A page
  not yet taken is stale even when there is no journal note for it.
- Physical-page views (xmem's sections) cannot be write-watched. There `guard`
  (a) asks Windows whether the range is a view, (b) makes each 64 KiB block
  read-only (`protect`, `GUARDS.protected`), (c) installs the vectored
  handler (`install`). The first title write to a block faults; the handler opens
  the block (gives write access back), notes it written, and the block is
  guarded again at a later asking, after `rest()` (3 ms, `GUARD_REST`; hot
  blocks rest longer, `hot_rest`).
- The title's ring of descriptor tables (the gap in front of R2,
  `victory-core` `r2gap.rs`) is memory the layer hands out, so it is not
  trapped (`ring_soft.rs::open_table_ring`, `VICTORY_TABLE_RING_OPEN`): when the
  ring comes into a block, the allocator's hook opens it and the next on the
  title's recording thread (no fault; the port 6 line tells the openings and
  their time), and `Guards::rests` leaves both unguarded while the ring hands
  out of the first. Both only make the watch answer "written": such a block is
  told at every asking until it is guarded again, and a later write faults.
- The title shows one physical page at several addresses. A block is clean only
  while every view of its page is read-only (`cover`, `protect_alias`); a
  fault opens the written view (`OPEN_ONE_VIEW` default on) and the others
  are left read-only but not clean. `views_mapped` looks again when the runtime
  maps a new view. More than `MANY_VIEWS` views of a page: not covered.
- What we write ourselves is told so it counts at all views: `watch::wrote`,
  `wrote_by`, `landing`, `landed_beside`, `writing` (notice before a
  kernel/runtime write: opens the blocks), `kernel_writing` (a file read: opens
  the blocks and keeps them open until the guard is dropped, because the kernel
  does not fault into our handler and a read would be cut short).
- `fresh.rs` (`MARKS`, off): a stamp per entry of the line; a pass that
  began after the title's call has all the call's bytes, so a copy whose last
  pass is younger than the group's stamp is left out. Our own writes are noted
  with `fresh::own` so a copy that overlaps one is taken again.
- `dirty.rs` (`DIRTY_PUMP`, off): epochs per 64 KiB cell, raised on every
  transition clean-to-maybe-written (fault, put beside a guard, our writes,
  mapping changes); a pump thread calls `Shadow::update` on spans that had no
  event for `pump_quiet` and certifies them. `DIRTY_CHECK=1` copies one in 64
  "clean" verdicts anyway and stops the pump for good if one differs.

### 4.4 The graphics heap fed by the title's statements: `heapfeed.rs`, `heap_events.rs`

Built 10/12, **off since 22/12** (`VICTORY_HEAP_FEED=1` turns it on, or `VICTORY_AB` naming it): it never fed. In 112 diagnostics runs with the hooks
in, no region was asked of the kernel, so none was audited or became fed, while the title's threads made some 10,000
statements a frame ([findings-cpu-hooks](../findings-cpu-hooks-2026-12-22.md)). It takes effect only when all seventeen
hooks of `heap_events.rs` are in (`apps/victory` `heap_feed_hooks`: every place
and structure offset is a title fact, `heapfeed.*`; missing or different bytes: "not hooked", the old path is untouched).

What it replaces: only the kernel's answer for some regions of the heap. The title says, at seventeen of its own
functions (a cache write-back of a range, the frame heaps' flip, transient pages released or kept at a kick or an
enqueue, a material's constants, a record, a draw record, a view's instance lists and the argument records and counters
the view's finish counts into), which byte ranges it has made final;
`heapfeed::written` sets one bit per 4 KiB part of the 64 KiB page in the region the range lies in. The regions are the
buffers of frame heaps 1, 2, 3 and 5 (`heapfeed.frame.fed`) and the transient pool, taken at each flip. The gpupool region
is not one: the title's write-back job states it whole every frame, so statements would copy all of it where the kernel
names the pages written. With `VICTORY_NATIVE_R2=2` and `VICTORY_NATIVE_R2_LAYOUT=wide` (the launchers) the card's
mapped memory holds the transient pool and most of frame heaps 3 and 5: those bytes are never asked about, are cut out of
the regions, and their statements save nothing. Frame heaps 1 and 2 (43.5 MiB) lie outside it.
Frame heap 4 is not among them (the title may place CPU-filled lists there; not shown otherwise), nor is anything else.

`kernel_written(first, last)` calls `heapfeed::ask`, which answers in the kernel's own form, (page, 4 KiB parts):

- region `Old`, or outside every region: the kernel, as before;
- region `Probing` (every region starts so): the kernel answers and is used; the bits are compared with it (`Region::audit`:
  parts the kernel found written that no statement had named, held one round so a statement that follows its write is late,
  not missing);
- region `Fed`: the kernel is not asked; the answer is the bits named since the last asking (swapped to 0, like the kernel's
  reset), and on one frame in `VICTORY_HEAP_FEED_AUDIT` (16) the kernel is asked as well, the union is used and the audit runs.

A region goes `Probing` to `Fed` after 240 audit rounds (frames in which it was asked) in which the windows of 16 rounds left
at most `max(8, 2 % of the pages found)` pages unnamed; it goes `Fed` to `Old` for the run on one window above that, and
`Probing` to `Old` after 8 windows in a row above it or when the kernel refuses its memory (view memory cannot be audited, so it
is not fed). The numbers are guesses (`VICTORY_HEAP_FEED_MISS`, `_AUDIT`, `_PROBE=1` to stay in the audit stage and read
the counts). `memory_changed` (map, unmap, remap, free over a region) sends the region back to `Probing`.

What our own writes do: the places that tell the watch of title memory the layer or the runtime wrote call
`heapfeed::layer_wrote` after the bytes are in (`wrote_by`, `landed_beside`, `KernelWrite` drop, `title_memory_written`,
`put_beside`), and `landing`, which is told before the bytes go in, calls `layer_will_write`: those pages are named for the
first asking of a later frame.

Where the bytes are (the three rules). The module moves no byte: the refresh that follows copies the named pages from title
memory into the heap's host copy and from there to the card once, as for a page the kernel names. 1. The title's list is read
by the card only after its statement (enqueue and kick hooks name the pages before the list reaches a queue; write-backs and the
flip name what the card reads later): an asking at the submission finds the bits, and a refresh reads the bytes as they are then.
2. What the layer wrote and owes is told by the calls above. 3. Statements only set bits; nothing is compared or sent that
the kernel's answer would not have sent, except pages a statement names that the title rewrote with the same value.

Not covered, stays as it was: frame heap 4; every region of Probing, Old or outside; the readbacks (what shaders write into the
heap and the title's CPU reads: the card's compare passes and the landings); the card-time saving of the sibling design (no
compare for ranges the card alone writes) needs that classification and is not here. What the saving is: the kernel's walk and
page-table flushes over the fed regions, a bit swap a page instead. Counters (diagnostics builds): the line "heap feed per
frame" (statements and MB inside and outside the regions, pages answered without the kernel, audits, pages found and not
named since the start, regions by stage).

With the hooks in, every build says once a minute on stdout ("heap feed:"): the kernel's askings a frame of that minute
that touch a region and those that touch none (count, ms, MB; a touching asking counts whole, so its ms is a ceiling for the regions together
and says nothing of one heap), and per part of the heap, since the start, the stages, audit rounds, pages found, never
named and named late, and 4 KiB parts found against named. The flight recorder has `heapfeed.kernel_us_regions`, `heapfeed.kernel_us_elsewhere`,
`heapfeed.pages_from_statements` and `heapfeed.audit_pages_missed`.

## 5. Step by step

### 5.1 One submission (the lane, `host/submit.rs::Host::submit_cut`)

1. `shadow::preparing(n)`: number of this submission (what `writing` counts a
   declared range for). With `PREP_WORKERS` > 1 a `Prep` holds it per thread.
2. `Batch::copy_spans`: the union, per copy, of what the lists' refresh steps
   name (from `HostList::summary` when `LIST_SUMMARY`, else a walk; sets are
   walked once, `sets::Once`).
3. `watch::ask_once(ranges)` (`ASK_ONCE`, default on): one asking for all the
   spans (kernel, guards, journal). Later `writes` calls of the submission are
   answered from the journal. `ask_once_end` ends it (at the end of the steps,
   and after any `Step::Run`, since it may write anywhere).
4. Behind flights in the air (late mode): `stale_under_flights` /
   `Batch::stale_from_spans` find copies a flight's shaders may be writing and
   that the title wrote since; `Shadow::merge_under_writes_with` puts the title's
   changed dwords in under the writes (compare with the snapshot, or with the CPU
   side for a card copy; at most 512 runs, 4096 with card steps) or, if it cannot,
   the flights are settled first (`settle_stale`). It leaves out what is left on
   the card (`lazy::held_in`, as `update` does): title memory there holds what
   the CPU's side holds, and a read would fault and fetch from the card
   (`VICTORY_UNDER_SKIP_LEFT`, on).
5. `Batch::refresh_front`: plan spans (`join_fronts`, spans end at a copy's
   first shader write of a part), `execute_refresh_batch`.
6. `execute_refresh_batch`: drop spans known to copy nothing (`drop_known`:
   `told_known` from the journal, `Shadow::nothing_new_in`, `nothing_new_since`);
   ask ahead for the rest if no standing asking; run the rest wide (long spans
   first, hot ones first) or on the lane if few; each span is
   `Batch::update` -> `Shadow::update`.
7. `HostList::run_deferred` per list: `Step::Refresh` adds to the batch;
   a step that writes title memory (`Step::Copy`, `Placed`, `Run`) first flushes
   the batch (`Batch::title_written`; with `TITLE_WRITE_RANGE` only the entries
   that overlap the written pages are dropped); `Step::GpuWrite` flushes that
   one copy (`flush_one`) and calls `Shadow::writing` (skipped if the same
   submission declared it already, `DECLARE_ACROSS_LISTS`).
8. End: `Batch::flush_with_fills` or `flush`; `memory::landed` pages are
   `update`d (by-address stores that must reach the CPU side before the send);
   `ask_once_end`.
9. `shadow::take_snapshots`: with `WIDE_BACK` the snapshot copies noted by
   `writing` are done here, on the wide pool, from C to the snapshot.
10. `host/card_work.rs::card_taken` -> `shadow::card_dirty(sent_as)` takes `Card::dirty`
    of copies touched (joined, minus what `lazy::cut` leaves on the card), notes
    them in `Card::sent` under number `sent_as`. `Host::card_before` records the
    send (`send::take` into the submission's own memory) and, per declared
    range, the compare pass after the lists.
11. Submit lists to the queue ([05-submission.md](05-submission.md)).
12. After the run, on settle or on the landing threads
    ([06-landing.md](06-landing.md)): `card_back` / relay landing for card copies;
    `copy_back_with` then `copy_back_done` for the others. `Flights::done`
    returns the ranges no other flight still holds; only then do refreshes
    take those ranges again.

### 5.2 One `Shadow::update(address, len)`

1. In place: return 0. The heap's one buffer with a gap (`NATIVE_R2=2`) has no
   tile under its first bytes, the table ring: a refresh, and the looks that
   tell it would copy nothing, begin after them (`Shadow::refreshed_from`,
   `VICTORY_RING_UNSENT=0` takes them again; the card drops them).
2. `busy = pending_cut(from, to)`: declared ranges not yet landed. With
   `DECLARE_LEARNED` (card copies) `learned_in` narrows `busy` to pieces found
   changed lately and their neighbours; with `DECLARE_BOUND` `declare::shader_writable`
   cuts out memory the title's protection bits say the GPU can only read.
   `lazy::held_in` adds pieces left on the card.
3. Gaps between `busy` go to `update_free` -> `update_skipping`. With many
   learned parts, `update_around` asks once and skips whole pages.
4. `update_skipping` asks `watch::writes(from, to, true)`. If it answers:
   `copy_stale` builds runs of pages never taken or written since (page
   written after its `copied` asking), marks them taken at this asking, cuts
   runs to the written 4 KiB parts for pages taken before (`by_parts`,
   `PAGE_PARTS`), then `take_all` (wide if over 1 MiB) -> `take` ->
   `take_now`. If it answers `None`: `watched = NOT_WATCHED` and the whole
   range is copied. `VICTORY_REFRESH_MASK_RUNS=1` (off) emits contiguous runs
   of set bits in those masks instead of visiting every 4 KiB part. It keeps
   the same clipping, ownership, upload ranges and write-watch answers.
5. `take_now(from, to, known)` (`known`: the copy held these bytes before):
   - card copy and (`changes_only` or `SEND_CHANGED`): read T once, compare with
     C by dword (`dword_runs`); only changed dwords are stored and noted for the
     card. A page never taken goes whole while no shader write was declared.
   - else, `known` + card copy + landing flag + `LAND_ECHO` + no `UPCOPY_CHECK`:
     `take_landed`: 4 KiB pages that a landing put into T are compared with C; equal
     pages are neither stored nor sent (counter `ECHO`).
   - else `Shadow::copy`: `copy_mapped` T into C, `changed()` (a kept snapshot
     is no longer current), `card_changed` (the range goes up whole).
6. If the whole span was taken (no skip, nothing left out), `memo` is set and
   `refresh_check` samples if `REFRESH_CHECK=1`.

### 5.3 What goes up, and when it does not

A byte of T reaches G only if all of these hold:

1. A submission has a refresh step naming its range (or the by-address
   `bring_up` names it), or the first-send/pretake path took it.
2. The range is not wholly under a declared, unlanded shader write
   (`pending`): there the title's bytes go in only through
   `merge_under_writes`, as changed dwords.
3. `nothing_new` and `told_known` do not know it unchanged: the journal says
   no page of the range was written after the copy took it (the copy's
   `copied` number is not below the journal's), and no guard fault opened a block.
4. The page was written by the title (write watch) or by us (`wrote`,
   `landing`...), or was never taken, or the memory is not watched.
5. For a card copy with `take_landed`: the 4 KiB page differs from C.
6. For `SEND_CHANGED` / arenas: the dword differs from C.
7. `lazy::cut` does not hold it on the card.

It does not go up when: the range is in place; the copy has no refresh in the
submission (shortcut named at the top of `shadow.rs`: buffers read through
directly indexed heaps keep what their first use copied); the page is clean by
the journal; a landing's own write echoes; the title wrote the same value over
the same value in a `SEND_CHANGED` copy (it cannot know); or the range stays on
the card after shader writes (`WC_NO_BACK`, `lazy`).

## 6. Pieces named in the scope

- **Windows, by-address arenas, exact copies, in place**
  - `lookup` order: thread-remembered answer (`QUICK_FIND`/`FOUND_KEEP`), the
    outside memo (`loose_mark`, `BUFFER_COPY_FAST`), the buffer map (64 nearest
    below), else `loose`. A buffer's copy is made on its first ask at the buffer's
    size rounded to 64 KiB. Order of kinds when made: `port::place_for` /
    `inplace::place_for` (in place, if on and the memory can be opened), a
    resizable-BAR buffer for write-combined memory (`WC_BAR`), else a PC buffer
    with a card side if `card_for` finds room.
  - Card sides: `cards()` (default on). Size limits from `card_limits`: min
    `CARD_BUFFERS_MIN_KB` (launcher 64 = every buffer), total `CARD_BUFFERS_MB`
    (launcher 1024; without it a share of the VRAM budget, `default_card_limits_mb`).
    `CARD_ROOM_FOR_BUFFERS` keeps room for render targets.
  - Windows: `new_window` gives a card side while `window_card_most` allows. With
    `HOT_ON_CARD` (off) `rebalance_hot` swaps card sides between windows by what
    shaders read (`crate::hot`, `src/hot.rs`, is this planner; it is not
    `host/hot.rs`). `let_go_idle` drops windows nothing names for
    `IDLE_FRAMES` (4) frames and an idle time in ms (a local of `let_go_idle`).
  - Arenas (`by_address`): CPU side + card side, `changes_only` always. What
    shaders store there is not brought back to T except what `memory.rs` names
    (results the title reads, at most `BACK` = 256 KiB buffers). The directory
    is one entry per 64 KiB page (`memory.rs` header). Missing pages are lost
    accesses; `memory::ready` makes the pages a dispatch can name before it runs.
    `MEMORY_FRESH`: a fresh arena's pages start taken at asking 1
    (`FRESH_TAKEN`), so the first refresh takes only what the watch names.
  - `exact`: copies of views by (address, len), at most 64 MiB, 4-byte aligned,
    kept while a list or slot holds them, idle ones swept (`MANY`=256,
    `LATELY`=512 askings, `EXACT_SWEEP_RARE`).
- **take_now / copy / take_landed / changes_only / SEND_CHANGED**: section 5.2
  step 5. `SEND_CHANGED` was turned off after run tile1-0 (indirect light lost,
  geometry exploded). `SEND_ONCE` (a page went up whole at its first refresh of
  a frame; so1, so2) was taken out of the tree: tried.md.
- **Declared writes** (`gpu_writes`, `writing`, `pending`, `Flights`): a
  range is declared once per list (`DECLARE_ONCE`, default on) and once per
  submission (`DECLARE_ACROSS_LISTS`). `writing` is idempotent per range; for a
  copy without card side it snapshots only the parts no earlier range holds
  (`BACK_CLASS` counts them); for a card copy it only records `pending`
  (the compare is on the card). With `relay` each range is counted per
  submission in `Flights`; `copy_back_done` / `Flights::done` return only the
  ranges no other flight holds. `WC_NO_BACK` and `WC_BAR` skip all this for
  write-combined memory: the range is only marked `written` and the shader's
  bytes stay on the card.
- **Crossed copies**: two host copies can cover the same title bytes (a window
  over a buffer, a view copy inside a window). A write by the card to one is
  landed into T; a refresh of the other takes it from T. Between the card's
  write and the landing the other copy holds older bytes. Nothing in `shadow.rs`
  moves bytes between copies (the shortcut is named at the top of
  `gpu_writes`). `watch::writing`/`landed_beside`/`wrote` tell the journal so
  other copies' pages count as written. A probe that counted refreshes taking
  bytes a flight may write through another copy is in the flicker patch (part 10,
  section 5.6; findings.md, crw1-1201-1102).
- **hot / learned** (`host/hot.rs`): per 64 KiB piece of a card copy, the frames
  a landing found it changed (atomics, set by the landing threads).
  `learned()` (`DECLARE_LEARNED` and `COMPARE_HOT`) narrows what counts as "under
  writes" to pieces changed in the last `LEARNED_FRAMES` and their neighbours;
  `DECLARE_PAGES` narrows to 4 KiB pages. The compare after the run still
  covers every declared piece, so a write elsewhere is found and its piece
  counts from then on. `COMPARE_RARE` (a cold piece compared later) is
  unsound and off.
- **dirty.rs, fresh.rs, torn.rs, beside.rs, stale_beside.rs, lean.rs, sets.rs**
  - `torn.rs` (`FETCH_CHECK`, with `RELAY_COPY`): hashes a fetched piece and
    marks it suspect when it is not what the flight ended with.
  - `lean.rs`: counters of the lane's walks; `spread` (`REFRESH_PROBE_US`,
    launcher 300) tries a small flush on the lane first; `Declared`
    (`DECLARE_ACROSS_LISTS`); `title_write_range`.
  - `sets.rs`: `CopySet` shared while the count of copies holds; `Once` /
    `Seen` skip repeats; `REFRESH_SET_CHECK=1` runs both forms and falls back
    to naive for the submission if they differ (warn id
    `E-GPU-HOST-SETS-REFRESH-SETS-WALKS-OVER`).
  - `beside.rs`, `stale_beside.rs`: hand fills / post-write refreshes /
    the stale pass to other threads. All off in the launcher (tried.md lists
    `FILLS_BESIDE`, `WRITES_BESIDE`, `STALE_BESIDE` as measured flat or worse).
- **lazy.rs**: pieces of a card copy that shaders write every frame stay on the
  card after `LAZY_LANDING_AFTER` (8) landings: T there is made
  `PAGE_NOACCESS`; the first CPU access faults into the handler, which lands
  the pieces (all other threads suspended meanwhile). Needs `safecopy::on` and
  private read-write memory in whole 4 KiB pages. Kernel reads into such
  memory fail instead of faulting (a shortcut named in `lazy.rs`).
  `VICTORY_LAZY_LANDING_ALIASED` (on in `play-defaults.txt`, `lazy/aliased.rs`) does the same for
  pieces in view memory the title shows at several addresses (the page pool,
  the big heaps): see 06, "Lazy landing through aliased views".
- **upcheck** (`host/upcheck.rs`, diagnostics): `UPCOPY_CHECK=1` compares, on the
  card, the card's word with what C held before a send and with the title's;
  where C and the title are equal and the card holds another value, a send
  puts an older value over. At rest it compares every copy whole with its CPU
  side every few seconds. It turns the echo path and the recording behind off,
  so its counts are not those of a normal run.

## 7. Switches

Kind: once = `OnceLock` read at first use; live = `toggled!`/`toggled_off!`/`asked_for!`
(read once, but with `VICTORY_AB=<s>,<NAME>` in an `ab` or diagnostics build it
flips while the title runs). `toggled!` is on unless the variable is `0`;
`toggled_off!` is off unless set and not `0`; `asked_for!` is on only if `1`.
"Code default" is what an unset variable gives. Many switches are off in code
and turned on by the launcher.

| Name | Launcher | Code default | What it changes | Kind |
|---|---|---|---|---|
| `VICTORY_CARD_BUFFERS` | not set | on | copies of buffers at or above the min size get a card side | once |
| `VICTORY_CARD_BUFFERS_MIN_KB` | 64 | by VRAM | smallest copy that gets one | once |
| `VICTORY_CARD_BUFFERS_MB` | 1536 | by VRAM | card bytes for such copies | once |
| `VICTORY_CARD_ALL` | not set | off | every copy gets a card side | once |
| `VICTORY_HOST_RAM_FLOOR_MB` | not set | off (0) | optional new card-local shadow copies require this much available physical RAM in MiB; unknown sample allows the copy; mandatory uploads and CARD_ALL fallback unchanged | once |
| `VICTORY_CARD_ROOM_FOR_BUFFERS` | not set | on | texture queue leaves room for them | once |
| `VICTORY_WINDOW_KB`, `WINDOW_TAILS` | 256, 1 | 4 MiB grid | window grid / tails | once |
| `VICTORY_COPY_BLOCK_MB`, `VICTORY_BAR_BLOCK_MB` | not set | 64 | MiB of a block of the pools windows and copies are cut from (1 to 64, a power of two; the BAR pool of windows in card memory is cut from it too; pieces over half a block are made on their own); smaller blocks empty and go back (`pool/mod.rs::block_for`) | once |
| `VICTORY_WINDOWS_ROOM`, `CARD_WINDOWS_MB` | not set | off / by VRAM | room for windows' card sides | once |
| `VICTORY_WINDOWS_BAR_MB` | 4096 | 0 | windows in BAR-mapped card memory | once (inferred) |
| `VICTORY_HEAP_FEED` | not set | off (`1` needs all hooks) | the heap's regions answered from the title's statements instead of the kernel (4.4) | live (hooks go in at load: `1` or named in `VICTORY_AB`) |
| `VICTORY_HEAP_FEED_AUDIT`, `_MISS`, `_PROBE` | not set | 16 frames, 8 pages, off | audit period; pages a window may leave unnamed; keep every region in the audit stage | once |
| `VICTORY_HOT_ON_CARD` | not set | off | swap card sides by shader reads | live (`asked_for!`) |
| `VICTORY_INPLACE` | 0 | 0 | windows (1) / buffers (2) in place | once |
| `VICTORY_INPLACE_CARD` | not set | off | window that would be in place gets a card side | once |
| `VICTORY_PORT_CONSTANTS` | 0 | off | title's 32-bit heap in place (also read by victory-hle) | once |
| `VICTORY_RELAY` | 2 | on (not in tests) | copy-back on its own thread, numbered sends, `Flights` | once |
| `VICTORY_RELAY_COPY` | 1 | off | fetch on the copy queue | once |
| `VICTORY_WIDE_BACK` | 1 | on | snapshots taken wide at the end | once |
| `VICTORY_ASK_LINE`, `_LISTS`, `_MS` | not set | off | one asking of the write watch for a submission and the lists behind it in the line, kept (up to 8 ms) for the submissions whose lists it holds (`host/ask_line.rs`, `watch::carry_*`) | live (`toggled_off!`) |
| `VICTORY_KEEP_SNAPSHOTS` | not set | off | kept snapshots; also turns `relay` off | once |
| `VICTORY_SNAPSHOT_PRESSURE_CAP` | 1 | off | under host pressure, cap the idle snapshot pool to 64 MiB of capacity on borrow/return; active snapshots and the normal pool policy are unchanged | once |
| `VICTORY_JOIN_RANGES_IN_PLACE` | 1 | off | merge sorted overlapping or touching shadow ranges in their consumed vector, without a second vector | asked_for! |
| `VICTORY_MEMORY_FAULT_SCRATCH` | 1 | off | reuse a bounded CPU vector for sorted shader fault pages; preserve duplicate faults and volatile read/clear order | asked_for! |
| `VICTORY_EXACT_BACK` | not set | on | write back run by run, not first-to-last byte | once |
| `VICTORY_SEND_OWN` | not set | on | sends read from memory of the submission | once |
| `VICTORY_SEND_CHANGED` | not set | off | card copies send changed dwords only | once |
| `VICTORY_WC_NO_BACK` (`_MIN_KB`, `_RANGE_KB`) | not set | off | shader writes in write-combined copies stay on the card | once (`_RANGE_KB` live when named in AB) |
| `VICTORY_WC_BAR` | not set | off | write-combined buffer: one copy in BAR memory | once |
| `VICTORY_LAND_ECHO` | not set | on | `take_landed` leaves equal landed pages | live (`toggled!`) |
| `VICTORY_LAZY_LANDING` (`_AFTER`) | not set | on if `safecopy` | pieces stay on the card until CPU touches | live; `_AFTER` once, 8 |
| `VICTORY_LAND_ONLY_READ` | not set | off | a touch lands only the piece touched and only it is not left again (`lazy.rs`) | live (`asked_for!`) |
| `VICTORY_LAZY_LANDING_ALIASED` | 1 | off | pieces in view memory the title shows at several addresses are left on the card too, every view no-access (`lazy/aliased.rs`; needs `LAZY_LANDING`) | live (`toggled_off!`) |
| `VICTORY_LAND_CENSUS` | not set | off | per copy fetched, put, lazy reasons, touch faults (diagnostics line) | once |
| `VICTORY_COMPARE_HOT` | 1 | off | piece history (needed by `DECLARE_LEARNED`); never narrows the compare | live (`toggled_off!`) |
| `VICTORY_DECLARE_LEARNED` | 1 | off | "under writes" = pieces found changed lately | live (`toggled_off!`) |
| `VICTORY_DECLARE_PAGES`, `COMPARE_RARE` | not set | off | 4 KiB narrowing; cold piece compared later (unsound) | live |
| `VICTORY_DECLARE_BOUND` | not set | off | cut ranges to what the title's bits let shaders write | live (`asked_for!`) |
| `VICTORY_DECLARE_ACROSS_LISTS` | 1 | off | declare a range once per submission | once |
| `VICTORY_ASK_ONCE` | not set | on | one write-watch asking per submission | once |
| `VICTORY_ASK_STANDS_FIRST` | 1 | off | the standing asking comes first | live |
| `VICTORY_ASK_TIGHT_KB` | 512 | unset | join asked ranges only if gap is small | once (inferred) |
| `VICTORY_LIGHT_REFRESH` | not set | on | bits-known clean, `nothing_new`, no re-copy of range ends | live (`toggled!`) |
| `VICTORY_PAGE_PARTS`, `TAKE_PARTS` | not set | on | copy the written 4 KiB parts, not the 64 KiB page | live |
| `VICTORY_PORT_GUARD` | 1 | off | shared guards lock, per-block claims, hot rest, view memory not asked of kernel | live (`toggled_off!`) |
| `VICTORY_VIEW_GUARD` | not set | on | views of one page guarded together; `0`: each address alone | once |
| `VICTORY_OPEN_ONE_VIEW`, `GUARD_REST`, `GUARD_HOT` | not set | on, 3000 us, on | fault opens one view; rest time; hot rest | live |
| `VICTORY_OPEN_RUNS` | 1 | off | one protect call for runs of blocks | live |
| `VICTORY_TABLE_RING_OPEN` | not set | on | the table ring's blocks opened by its allocator; the one being filled and the next not guarded | live (`toggled!`) |
| `VICTORY_CLEAN_FAST` | 1 | off | one journal look for all spans, memo first | live |
| `VICTORY_REFRESH_MEMO` | 1 | off | span told known from the copy's last answer | live |
| `VICTORY_REFRESH_SET` | 1 | off | one `RefreshSet` step for by-address copies | once |
| `VICTORY_STALE_FROM_SPANS` | 1 | off | stale pass from the submission's spans | live |
| `VICTORY_UNDER_SPREAD` | 1 | off | title bytes under writes, a copy per thread | live |
| `VICTORY_UNDER_SKIP_LEFT` | not set | on | the stale pass does not read what is left on the card | live in ab |
| `VICTORY_TITLE_WRITE_RANGE` | 1 | off | a title write drops only overlapping ahead refreshes | once |
| `VICTORY_JOIN_PARTS` | 16 | 1 | parts of submissions prepared as one | once, live in AB |
| `VICTORY_WIDE_MORE` | 1 | off | more threads in the wide pool | once, live in AB |
| `VICTORY_REFRESH_PROBE_US` | 300 | off | try small flush on the lane first | once |
| `VICTORY_PRETAKE` (`_PIECES`, `_MB`, `_MAX_KB`) | 1 (`_PIECES` 1) | off | first whole copy while loading | once |
| `VICTORY_FOUND_KEEP`, `BUFFER_COPY_FAST`, `LOOSE_READ_FIRST`, `EXACT_SWEEP_RARE` | 1 each | off | lookup speedups | live |
| `VICTORY_MEMORY_FRESH` | 1 | off | fresh arenas start taken | once |
| `VICTORY_MEMORY_*` (DIRTY, LEAN, QUIET, LAND_SENT, ASK_RUNS, ARENAS_AHEAD, BUFFER_FAULTS, FAULT_PAGES) | 1 (`FAULT_PAGES` 40000) | mostly off | by-address memory paths | once |
| `VICTORY_MARKS` | 0 | off | skip copies fresher than the group's stamp | live |
| `VICTORY_RING_UNSENT` | not set | on | the table ring, mapped to no tile of the heap's buffer, is not copied into it | live (`toggled!`) |
| `VICTORY_EARLY_SIGNAL` | 0 | off | fence signalled early (see 05) | live |
| `VICTORY_DIRTY_PUMP`, `DIRTY_CHECK` | not set | off | write-behind pump and its check | live (`asked_for!`) |
| `VICTORY_FILLS_BESIDE`, `WRITES_BESIDE`, `STALE_BESIDE` | not set | off | work handed to other threads | live |
| `VICTORY_REFRESH_CHECK` | not set | off | sample 256 bytes per block after a refresh | once |
| `VICTORY_UPCOPY_CHECK`, `FETCH_CHECK`, `REFRESH_SET_CHECK`, `TITLE_WRITE_RANGE_CHECK` | not set | off | the checks named in 6 | once |
| `VICTORY_REFRESH_SPLIT` | 1 only with `diag` | off | the "host copies' refreshes" line | once |

Use `-More @{ VICTORY_X = '1' }` with the launcher script: it clears every
`VICTORY_*` of the shell first (AGENTS.md).

## 8. Invariants and races

Invariants (what must hold; what breaks):

1. **A range declared written is never refreshed over.** `update` leaves
   `pending` ranges alone. If it did not, a refresh would put the title's older
   bytes over what shaders of a flight in the air were writing. The title's
   own command memory shares the big GPU heap with what shaders write, so
   `copy_back` writes only the bytes the GPU changed (a whole-range write once
   broke the title's fence list; comment of `copy_back`).
2. **Shader writes happen only in declared ranges.** Cards copies `written`
   rely on it (the compare covers only declared ranges). A write through an
   undeclared view is seen by later shaders but goes back to the title only the
   next time a declared range holds its piece (comment of `cards()`). This is
   why `KEEP_SNAPSHOTS` is off.
2a. **A fed region is asked of the kernel never, or only in an audit frame.** What the title writes there without a
   statement is found by the audit (`Probing`, and one frame in 16 once fed) and sends the region back to the old path; a write of
   ours that no call of 4.4 told is the same kind of miss. A landing is named a frame late on purpose (`layer_will_write`).
3. **Order of the declaration and the pump.** `declared` is set (SeqCst)
   before `writing` looks at `pumping`; the pump sets `pumping` before it
   looks at `written`. Either the pump sees the declaration and copies nothing,
   or the declaration waits. Breaks: a CPU copy of title bytes beside shaders
   writing the same buffer.
4. **A page is clean only while every view of its page is read-only.** The
   guards' bits, the journal and `views_mapped` keep that. `VICTORY_REFRESH_CHECK=1`
   finds blocks that differ on three refreshes in a row (a write through a view
   nobody told: DirectStorage page destinations). The enumeration of a page's
   views is `inplace::pages_of` (also `shown_elsewhere`, behind `watch::elsewhere`
   and `cover`); a piece left on the card through views (`lazy/aliased.rs`) is
   no-access in all of them, or none, and that is the same enumeration. While it
   is so the page is neither clean nor guarded again (`lazy::overlaps` keeps
   `protect_here` and `protect_alias` off), and the piece's blocks are guarded
   or open all alike. Two owners then change the protection of the same page
   (the guards, and `aliased::hold` with the landing), under no common lock, so
   each notes itself before it looks for the other: `unguard` sets
   `protecting::OPENING` and then looks for pieces, arming sets `PROTECTED` and
   then asks `lazy::overlaps`, a change of mapping makes `changes()` odd and
   then lands what is there; `hold` registers the piece and then looks at all
   three. A piece noted read-only and left between an opening's two steps went
   back read-only when it landed, with no guard in the books to open it: the
   title's next write there was an access violation (run `am-6-1219-0549`).
5. **Kernel writes must not hit a guarded block, or a piece left on the card.**
   `kernel_writing` opens the blocks and keeps them open, and lands what is left
   on the card there first, in private memory or through views
   (`lazy::land_for_kernel`; the section window's writes do the same in
   `aliased::pages_writing`). The write is listed in `KERNEL_WRITES` so that no
   piece is left there meanwhile. Until 22/12 only the pieces left through views
   landed: a file read into a private piece failed (`ERROR_NOACCESS`). A
   kernel-mode **read** of such memory still fails (the shortcut, open).
6. **Relay merges leave bytes the card has not received.** `card_merge_relay`
   skips `Card::dirty` and `Card::sent` offsets newer than the fetch; else a
   title byte the card had not yet got would be taken for a shader write.
7. **Lock order**: `merging` before `before`; the lane holding `before` must not run
   another refresh's job (`SOLO`); try-lock `copied` while the journal is held.
8. **A copy's identity is its `id`**, not its address.
9. Title pointers are untrusted: reads go through `copy_mapped`, `read_into`.

Known faults and open questions (heading in the doc named):

- **The flicker (findings.md, "The flicker, by exclusion...", "The cause of
  the flicker (dipe-1201-1207)", "One piece of title memory, two host
  copies (crw1-1201-1102)").** A landing put an earlier flight's results over
  ring memory the title had given to the new frame, or a page went up whole
  between two submissions over what the card wrote in it since. `EARLY_SIGNAL`
  and `MARKS` were the two that made it worse; both are 0 in the launcher since
  1/12 (tried.md). `WC_NO_BACK=1 WC_NO_BACK_MIN_KB=1024` removed the added
  flicker (wcn1-1201-1256) but is not a fix: hair and plants were gone for
  whole stretches (so2). The added flicker is still open (`EARLY_SIGNAL` and `MARKS` stay off). The
  launcher's own vanishings are solved: the title writes descriptor records again
  between a list's translation and its submission; `VICTORY_THIN_VERIFY` looks
  again at the submission (02, section 5.2; findings.md, vf3).
- **`SEND_CHANGED` off since run tile1-0**: the room lost its indirect light and
  its geometry exploded; run bis1-0 right without it (comment of
  `send_changed`). snd1/snd2 showed it did not cure the flicker, and was slower.
- **`COMPARE_RARE`**: a write found up to three frames late (tried.md,
  "Unsound or refused"). The test
  `host::upcheck::tests::cold_piece_is_visible_when_its_queue_fence_completes`
  reproduced a defect of the old `COMPARE_HOT` shortcut (findings.md, search that
  name); the shortcut was removed from `host/hot.rs` (see its header).
- **`STORE_MARKS`** (tried.md): its check had a bug (half of the changed pieces counted as unseen); not for use until the corrected check is run.
- **Windows over buffers**: windows are refreshed whole for asks without a
  length, over buffers that have copies of their own; whether a shader reads
  those bytes there is not known (findings.md, crw1 paragraph).
- **First-use copies**: the shortcut at the top of `shadow.rs`: a buffer read
  only through directly indexed heaps keeps what its first use copied.
- **Pump** (findings.md, "Write-behind pump"): built, not run in the game;
  single run `DIRTY_PUMP=1` had p99 266.2 (not repeated).
- **Protection changes**: `OPEN_AHEAD`, `COVER_RUNS` (findings.md, "Fewer
  protection changes in the write watch") were flat and are not in the tree
  as switches I found (inferred: the patch is kept outside the repo).
- **Memory**: copies are PC memory; `docs/tried.md` and `field-notes.md` hold
  the per-owner numbers ("Memory by owner...", 2026-11-27). Under 3 GiB free
  the layer pages (AGENTS.md).

Final ranges (`VICTORY_STREAMED_FINAL`, off; `finals.rs`, `victory-core/src/finals.rs`): the title's pager hooks
announce a streamed resource's physical chunks. A copy that no shader writes takes a final range whole once and later
refreshes pass over it. A write of ours to title memory, a change of mapping, a declaration of shader writes, or a
physical chunk release (including a slot on a still-committed pager page) ends the range. A read lease serializes final
refreshes against these invalidations. `VICTORY_FINAL_CHECK=1` detects writes nobody announced. The 05/12 live runs
had about 8,500 active ranges but passed over no refreshes, so they did not demonstrate a speed gain or exercise the
checksum-on-skip path (see `docs/tried.md`).

## 9. How to look at it

Log lines (the log is under `%LOCALAPPDATA%\victory\logs`; most counters of
this part exist only in diagnostics builds, the launcher's `diag` argument; grep
the exact words):

- `card buffer limits`, `a buffer's host copy is in the card's memory`,
  `large buffer copied to the host`, `write-combined title memory:` (made
  copies, once each).
- `refreshes that asked per frame, all threads` (`upd_line`: asking ms, copying
  ms, bytes), `refreshes per frame (VICTORY_REFRESH_MEMO` (memo told / not),
  `write-watch questions per frame, all threads` and
  `the guards' question per frame` (`writes_line`), `renderer port 6` (guards,
  `bits.rs`), `host copies' refreshes, per frame (VICTORY_REFRESH_SPLIT=1)`.
- `shader writes looked for on the CPU per frame` (`back_line`),
  `fork-joins on the kept threads, per frame`, `adaptive fork-joins`.
- `landings in title memory looked at by refreshes per frame` (echo),
  `bytes of submissions' own sent up per frame (VICTORY_SEND_OWN)`,
  `windows by what shaders read (VICTORY_HOT_ON_CARD)`,
  `compare hot: copy` (`host/hot.rs`), `list summaries per frame`,
  `refreshes done ahead, per frame, at title writes`,
  `buffer views off their copy's elements` (`exact_line`),
  `walls trace:` (`VICTORY_WALLS_TRACE=1`).
- Warnings: `E-GPU-SHADOW-DECLARATION-SHADER-WRITES-WAITED`,
  `E-GPU-HOST-SETS-REFRESH-SETS-WALKS-OVER`, `a host copy of title memory is stale after its refresh`
  (`REFRESH_CHECK`).

Probes: `VICTORY_REFRESH_CHECK=1`; `VICTORY_UPCOPY_CHECK=1` (the vanishings'
tool; changes the path); the other flicker probes (cross watch, dip) are a patch outside the tree (part 10,
section 5.6); `VICTORY_FETCH_CHECK=1`; `VICTORY_REFRESH_SET_CHECK=1`;
`VICTORY_TITLE_WRITE_RANGE_CHECK`; `VICTORY_DIRTY_CHECK=1`; `VICTORY_DECLARE_CENSUS=1`
(`declare.rs` miss counter); `VICTORY_MAP_STATS`, `VICTORY_PORT_GUARD` counters;
`VICTORY_AB=<seconds>,<NAME>...` for an in-run A/B of any switch listed live
in section 7 (docs/measuring.md). Replay of a recorded frame
(docs/replay.md) is for card-side changes, not for this part: refreshes read
title memory that a replay does not have (inferred).

Tests: `shadow.rs` and `shadow/` (42: `Flights`, merge, runs, windows, card limits, `SentRuns`, pieces),
`watch.rs` and `watch/` (62: askings, guards, views, journal; the tests are in `watch/tests.rs` and the `watch/*_tests.rs` files), `dirty.rs` (9), `host/sets.rs` (9),
`host/refresh_tests.rs` (9: refreshed ranges hold title memory, landings and light
refreshes together, title bytes under writes, unchanged ranges known, a changed
span never told known, fresh memory), `host/tests.rs`. `fresh.rs`, `lazy.rs`, `host/hot.rs`,
`host/stale_beside.rs` have none of their own. Per AGENTS.md these are run once
before a commit (`cargo test --workspace --locked`); the tests use constructed
bytes (`Shadow::copy_of` makes a copy with no host buffer).

## 10. Costs

Measured, by run (findings.md; the PC and the street save differ between runs,
a pair of runs is worth about +-1 ms):

- `PORT_GUARD` -1.15 ms median (ab3, 23 of 32 pairs); `WIDE_MORE` -0.85;
  `HEAPS_ON_CARD` -1.10 (nv6). Before port 6 the guards' lock cost 58-62 ms a
  frame of all threads' time, 20 of it in refreshes (run best-1, comment of
  `port_guard`).
- `LIGHT_REFRESH`: before it a frame asked about view memory some 1,500 times,
  94 ms of all threads' time, mostly waiting (run record-1, comment of
  `light`). `LIGHT_REFRESH=0` p50 61.4 in a single run (findings.md).
- `REFRESH_MEMO`: of ~17,000 spans a frame 92 % known to copy nothing; threads'
  questions 9.0-9.5 to 0.5 ms (memo-ab2); on the lane it cost 1.9 ms so the
  frame stayed. In the tried.md table: `REFRESH_MEMO` -0.8, `OPEN_RUNS` -0.4
  (d2-d8, noisy); `CLEAN_FAST`, `JOIN_FLAT`, `UNDER_SPREAD` submit -0.5 to
  -0.6 each; `DECLARE_LEARNED` -0.6; `COMPARE_HOT` -2.7 (measured when it
  narrowed the compare; today `host/hot.rs` says it never does).
- Card copies: the skinning list went from 50.5 to 4.5 ms when its copies moved
  onto the card (run 75, comment of `cards`). Gameplay 21-25 fps with 1,979 MB
  of copies on the card against 3 fps with 592 MB (2026-11-26 logs named in
  `default_card_limits_mb`).
- `PAGE_PARTS`: 29 MB a frame written against 114 MB copied (session
  play-1125-0203, run cpu-2).
- Refresh work seen on the lane: `refresh_front` 1.66 ms and the stale pass
  1.05 ms a frame in p10-1129-2144 (comment of `stale_beside.rs`); a flush's
  median is 94 us, the slowest ten of 273 are 29 % of the wall (run tl0).
- Submitting thread of run 9 (foxhound-20261126-232504): 55-80 ms a frame, asking
  the write watch 16, steps 19-20 of which refreshes 10-11 (comment of `lean.rs`;
  the run is old).
- `WC_NO_BACK`: 360 of 730 MB a frame compared lay in write-combined memory,
  36 MB a frame came back (log coolfox-20261126-184458, comment of `wc_no_back`);
  p95 30.5, not a gain of time (wcn1).
- Not measured here: the cost per switch of `LAND_ECHO`, `PRETAKE`,
  `LAZY_LANDING`, `DIRTY_PUMP` in the current launcher set; `SEND_ONCE` (removed) cost
  25 MB a frame more (6,000 pages, so2). Read findings.md by grep of the name
  before quoting any number.
