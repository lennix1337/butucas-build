# Build brief: graphics tables read by number

For one builder who has read nothing. Read `AGENTS.md`, then `docs/render/README.md`, `02-recording.md`,
`03-descriptors-and-constants.md`, `04-memory-copies.md`. All paths below are under `crates/victory-gpu/src/`.

## What it is

Before a draw or dispatch, `draw/tables.rs::State::tables` gives each descriptor table of the title a place in the host
view heap. A table that cannot be the title's own slots is made afresh: `n` descriptors are copied into `n` dynamic slots,
some 8,000 tables a frame. The table's value, a user-data root constant, is `32 * first slot`; the program takes
`value >> 5` as the heap slot.

New, for graphics programs only: such a table is `n` words of 4 bytes in an **index buffer**, word `k` being the heap slot
of entry `k`'s view; the value is `32 * first word`; the program reads `index[value >> 5]`. A view's descriptor is made
once and stays. Compute is as today.

Measured before building: processor, -10.45 thread ms of `State::tables` in the list bench with placed views standing
(8.9 to 11.1; [num-real](findings-num-real-2026-12-23.md), reproduced by a second reader); 91 % of records are in graphics
tables, so about 9.5. Card, +0.31 ms; picture the same draw by draw ([num-card](findings-num-card-2026-12-23.md)).

**Open before the gain is believed:** a new placed view costs a miss. Lock-free and without the source read it was 1.5
thread ms if all 3,240 of the bench's placed records a frame were new; through a global lock with `view_at`, `source()`
and a box it was 5.3, which leaves a saving of about 5, under the stop rule of 6. How many of the title's records are new
is not known. Step 0 settles that.

## The switch

`VICTORY_NUMBER_TABLES=1`, off by default, read once (translation differs). Unset: nothing changes, byte for byte.
Options, not part of this build: a window's place as its number with the program building the view (-3.2 bench thread ms,
needs translator work and a card measurement); compute programs too (+0.54 ms card, up-load: rejected).

It does not go with `VICTORY_NATIVE_DRAW` or `VICTORY_TITLE_TABLES` (their own index form, every stage): if either is on,
this is off and says so once.

## What is there already

- Translator: `victory_shader::emit::set_index_tables(slot | INDEX_GRAPHICS_ONLY)`; `Shader::reads_index_tables()`;
  `lower/descriptors.rs::table_entry` emits the load. Keyed in the shader cache by `host_settings`. Samplers, bindless
  heaps and root descriptors are not touched.
- `descriptor/host.rs` (near line 313) calls `set_index_tables(crate::draw::native::slot())`: add the new switch there.
  The index buffer's raw SRV sits at one fixed slot of every host view heap (`native::slot()`: the one before the null
  slot); find how `native::index_buffer()` puts it there and use the same.
- `draw/native.rs`: a mapped card buffer in blocks of 4,096 words, a list's blocks given back in `Native::done` from
  `State::tables_done` (`Native::entries`). Reuse the mechanism, not the contents: its block 0 is null indices, and the new
  buffer begins with the identity.
- `draw/native_kept.rs`: views that stay, found by record words without a lock, a new slot for a new source, retired after
  `LAG` frames, submitted work and (with `VICTORY_NATIVE_STAGE_EPOCH`) every older recording; bounded, with the list's own
  slot when full. **This is the version map. Use it; do not write another.**
- `draw/tables/numbers.rs` (test builds): the prototype of the walk (`emit_numbered_group`) and the stamp. Take the walk.
  Do not take `kept()`, `Shared`, `list_done`, `card_words` or `window()`'s memo lifetime: see the stale cases.

## Structures and lifetimes

| thing | where | lives |
|---|---|---|
| index buffer: words `[0, H)` | card memory the CPU maps (`host.mapped_card_buffer`), `H` = `view_heap_limit() + 1`; word `k` = `k`, written once at creation | the process |
| index buffer: blocks of 4,096 words past `H` | the same buffer | one recording: taken by a list thread, given back in `tables_done` after the list ran |
| kept view: record words -> heap slot, source, host resource | `native_kept` | until unused `AGE` frames or replaced, then retired as above |
| window slot (raw view of the card's buffer) | dynamic slots in `State::dynamic` | the recording, as today's table slots |
| the recording's numbered tables: `(table, n, hash of records)` -> first word, made bits, ready stamp | a map of `State`, **its own**, not `fresh_tables` | the recording; cleared in `tables_done` |
| stamp "this view is already brought up to date" | list thread, by slot **and publication number** | until the list, its epoch, `copies_mark`, texture count, tested depth (unordered: written title memory, stores) change |

Entry numbers are below 2^27 (the value is 32 bits). The index buffer is write-combined: write it, never read it. Gather
a table's words on the stack and copy once.

## The identity is what makes it safe

`index[s] = s` for every heap slot `s`. So a graphics program given a today's-way value reads today's slot. Every case
that is awkward takes today's path, per table, with no further code: tables with constant buffers, direct tables (the
title's own slots), tables set by indirect arguments, a draw of a program with a role, a full index buffer, a view that
cannot be kept.

## Order of the steps

0. **Count new records.** `descriptor/host/source_count.rs` counts a record as `changed || frame changed`, so it cannot
   say how many are new. Count first sights apart (sampled keys, collisions told). Read it from one run that happens
   anyway. If new placed views times the miss cost measured in step 3 leaves under 6 thread ms, stop.
1. Barrier order in the check: `LISTBENCH_ARMS=check` compares sets and states. Make the test list keep the sequence of
   barriers and deferred steps and compare that too. Unordered views stay out of the stamp if it differs.
2. The switch, the translator flag, the index buffer with its identity. With the switch on and no numbered table, the
   picture is today's (the replay has shown the programs; this shows the buffer).
3. The miss in the bench: an arm that goes through `native_kept` for every placed view made new each frame (the real
   path: `view_at`, `source()`, publication, retirement). This is the figure for step 0.
4. A flag on the translated program that says it reads the index (`HostShader`, in `.iface`), set where `table_entry`
   emitted a load or could have. Number a stage's table only if `!compute`, the flag is set, the stage has no
   `shader.role()`, the group has no constant buffer, and the heap is the one the index was made for.
5. The walk (`emit_numbered_group`) in the player's build, returning `32 * (H + first)`; null or unresolved records write
   the heap's null slot, not 0; resource objects and placed views through `native_kept`; windows in the recording's slots.
6. A stats line: tables numbered, numbers, views made, views full (own slot), index blocks refused (table went today's
   way), mismatches.

## Stale cases, and what rules each out

| case | ruled out by |
|---|---|
| the title rewrites a record before it submits | `thin::looked_at` for every record read, as today; `verify` translates the list anew |
| the title rewrites a table after the list ran | the numbers are ours, per recording; nothing is indexed like the title's ring |
| a view's source is replaced (buffer copy, texture copy, first level, levels shown) | a new slot; lists recorded before keep the old number and the old slot holds its resource until retired. Never rewrite a slot in the air; a queue stop does not fix it (lists recorded and sent in other orders) |
| an entry of the views table reused (new generation) | the generation is in the record words, so in the key |
| the old slot's "already ready" stamp answers for the new view | the stamp is keyed by publication number |
| the index words overwritten while the list is in the air | blocks come back only through `tables_done` |
| a list translated again, or joined | new blocks and a new map; the old ones go with the old recording |
| compute reads a graphics table | compute never numbers; the map of numbered tables is separate, so a compute draw cannot find a numbered `first` |
| our own passes take a draw's tables (`ambient_tables`, `draw/dispatch.rs`) | roles are not numbered |
| a program not translated with the read (replacement packs, `pipeline/replace.rs`; decal capture; a shader set taken in live) | the flag of step 4; check that `replace.rs` and `decal_capture.rs`, which refuse when `index_tables() != 0`, look at the stage and not the setting |
| the program computes an entry past `n` | today it reads another table's descriptors; numbered it reads another table's numbers. Same fault, not made by this |
| the raw view of a window outlives the recording | window slots are the recording's (`State::dynamic`), and the thread's memo of windows is keyed by the recording |
| a numbered list's resources freed while it runs | today the list holds what its tables show (`VICTORY_LIST_HOLDS`); here the kept view holds it until retired. Check that retirement waits for submitted work |

## Checks

- `cargo clippy -p victory-gpu -p victory-shader --all-targets --locked -- -D warnings` (with and without
  `victory-gpu/diagnostics`), `cargo test -p victory-gpu --lib -- descriptor:: draw::`, `cargo xtask policy`.
- Bench: `scripts/lab/listbench.py`, `LISTBENCH_WINDOWS=4 LISTBENCH_WINDOWS_NEW=1 LISTBENCH_PAST=90`, arms in turn, paired
  differences over several processes; `LISTBENCH_ARMS=check` with zero refused. The bench binds compute and tests no
  depth: add a graphics variant with a tested depth target and written textures.
- Picture: the walk of num-card again if the translator changed.
- One run, when the owner allows it: the stats line, mismatches 0, plants and hair in the video, p50/p95.
