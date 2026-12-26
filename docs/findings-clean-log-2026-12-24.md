# The warnings of the openings of 24/12 (claude/clean-log; code and logs only: not compiled, not run)

37 openings of 24/12 that left a log (`profile/set1224-*`, `all1224-*`). No ERROR line. WARN lines, and in how many openings:

| id | lines | openings |
|---|---:|---:|
| `E-GPU-PERF-DROP` | 59 | 37 |
| `E-GPU-PIPELINE-MANY-RECORDED` | 42 | 37 |
| `E-GPU-RT-STRUCTURE-NO-ROOM` | 172 | 25 |
| `E-GPU-QUEUE-BEHIND-QUEUE-STILL-STOOD-WAIT` | 20 | 20 |
| `E-GPU-FREEZE-*` | 34 | 5 |

## Ray tracing structures with no room: a structure lost for good

- [data] All 172 lines say `a build` and give no range. 29 pairs of address and host size; 88 lines are of 210,048 bytes.
  In 21 of the 25 openings every line is of one address; in 17 of them they are the eight of the old cap, in
  consecutive frames. No `host ray tracing: no buffer` in any opening: it is not a slab that could not be made.
- [code] A line with no range comes only from the recording (`rt/record.rs`), for a structure whose range was already
  known too small and was let through for a range of ours. Both lease switches are on in these openings.
- [code] The title's host size is larger than its range because the range is sized by the console builder's prebuild
  answer. A range of ours is the right place, and there is one.
- [inferred, from the two lines above] The only route that refuses such a structure every frame is an **update with
  nothing standing**: it got no range of ours (that was for new builds only), the refusal took the record out, and the
  next update met the same. A full build would have been placed.
- [code] A second kind said nothing at all: an update with nothing standing whose full size **fits** the title's range was
  placed at the call and refused at the recording (`updating` with no source), every frame, with no line. How many is
  not known (the counter is at debug level). The same mend covers it.
- [code] It was made a full build until 10/12 (586b68fcb), which refused it so that a larger build could not run into a
  compacted range. `calls.rs` went on sizing it as a full build and its comment still said it was made one.
- [code, the title's] An update's source is its destination, always (the batched build call, `D:\VIctory-data\rea`).
  It decides by its own flag and does not learn of our refusal. Its other flags are the same for builds and updates, so
  a structure built this way takes the next update (the layouts are equal; `UpdateLayout::compatible`).
- **Mended** (`VICTORY_RT_UPDATE_BUILDS`, on; 0 as before): at the call, an update with nothing standing loses its update
  flag and is placed as a full build: in the title's range if the full size fits, else in a range of ours. The same
  inputs give the same triangles, so rays meet what the console's refit holds. Cost: one full build where the refit was
  refused; updates go on from it. A structure that was missing is now updated and traced: that card time is **not
  measured**.
- Not known: what took the structure away the first time (a compaction copy refused while its source waits to be recorded
  is the candidate, [code]; its counter is at debug level and in no log of today). The mend holds whatever it was. A
  structure that is **never** updated and whose compaction copy is refused stays missing, and nothing says so.
- The line now says the 1st, 2nd, 4th .. refusal with its number, and names an update when the refused job still was one.

## A queue still stood at a wait at a present

- [data] Said once in an opening (the message was once only), 20 of 37, always a wait for a memory value. From the flight
  record: the line had stood 0 to 38 ms when the present made it pass (median near 10).
- [data] It is a burst at one moment, not every frame: `waits not met at a present` is above 0 in 24 of 2,869 lines, at
  most two in an opening (up to 0.31 a frame). It comes as the world appears (from 5 s before to 10 s after the first
  line with thousands of draws; 40 to 72 s after the start).
- [code] It is passed, so what is behind it runs before what it waited for was written: harmless is **not** shown. The
  message gave only the queue (no log says which queue an address is), so whose wait it is cannot be read from any log.
- **Not mended.** The line now says the address, comparison, reference, the value there, the queue's kind and which
  end-of-work value of the line meets it (in a submission with no present before it, behind a present, in one not
  translated yet, or none: a shader's store, the title's own write or a later submission), and says again at the 2nd,
  4th .. such wait. One run of the next executable names it.

## Many different pipelines recorded

- [data] 37 openings reach 2,000; at most one pipeline was made after that (`made_late` 1, in 5 openings). Every pipeline
  came from our library (`made=0`, `misses=0`): no creation hitch.
- [data, the book of known pipelines (written 20/12) and the early list (24/12), `lab/code-only/clean-log-scripts`] They are the title's own permutations,
  not a key of ours too wide: 4,405 graphics pipelines started early over 2,358 shader sets, each a different
  description. 599 sets have more than one (2,074 descriptions): they differ in stencil (267 sets), depth bias or bounds
  (185), blend or write mask (159), target formats (150), depth format (113), rasterizer (83), depth (65).
- [data, by my reading of which fields D3D12 ignores: inferred] Without the ignored ones the 4,405 are 3,833: 572 (13 %)
  differ only in fields nothing reads. `VICTORY_PSO_INTERN` shares only exactly equal state.
- **Not built, nothing changed.** No frame time is at stake today. Sharing the 572 would save driver memory and put off the
  256 MB of compiled code ([late game](findings-late-game-2026-12-23.md)); how much is not measured (at most some 60 MB
  at 108 KB a pipeline, less if the driver already holds equal code once). The message stands: its cause does.

## The others

- `E-GPU-PERF-DROP`: the goal's own line (p95 over 16.7 ms): 44 lines say paging (all at the start or the load), 15 say
  phase, all 31 to 63 s into an opening. It stands until the goal is met.
- `E-GPU-FREEZE-*`, 5 openings, all between 19:49 and 20:01 UTC: a frame stood 0.3 to 8 s, most in
  `waiting for landings`. In one (`all1224-1654`) the card's own stamps show a submission of ours 4.2 s long and one of
  the title's compute queue 3.1 s long; `nvidia-smi`'s samples of that opening average 200 W, 100 % busy, 0 % memory.
  **Cause not established**: another program on the card (other lab work ran that evening) or a shader of the frame that
  runs for seconds. None of the 32 other openings has one. **Open.** `E-GPU-FREEZE-CHUNK-POOL` is the freeze's detail.

## To check when the PC is free

Nothing here was compiled.

1. `cargo clippy -p victory-gpu --all-targets --locked -- -D warnings`
2. `cargo test -p victory-gpu --lib --locked -- queue::behind rt::`
3. `cargo test -p victory-core --lib --locked errid`, `cargo xtask policy`
4. In the next game run that is allowed: no `E-GPU-RT-STRUCTURE-NO-ROOM` saying `an update` or with `nth` above 1; read
   the `what=` of the queue line. With `VICTORY_LOG=warn,victory_gpu::rt=debug` on a diagnostics build, the census says
   `updates without a structure (full builds)` and `compaction copies refused` per frame.
