# larp-more-better review (2026-12-22)

Source: [larp-more-better/larp-more-better](https://github.com/larp-more-better/larp-more-better), read at `82a3657`
(v0.8.1, 21/12). Ours: `e997372c3` (main). Read, compare and report only: nothing was built, replayed or run for this
page, and no code of theirs was copied.

How to read the claims: **[code]** means the lines were opened in both trees by the reviewer. **[agent]** means a helper
agent opened them and the reviewer did not repeat it. **[inferred]** means a conclusion with no direct proof. Their
numbers are quoted as theirs. A gain with no measurement says "unknown", with the arithmetic of a bound where there is one.

## Summary

**Relation to us.** It is a branch of larp-frontier (hosted on another git server, never reviewed here), itself a branch of
the upstream larp line. By distinct lines of code with the crate names normalised, it holds 92 % of the upstream snapshot of
5/12 that we reviewed, and about 14 % of its lines are also in our tree. About 305,000 of its non-trivial lines are in none
of the forks we reviewed before. So most of it is a cousin of what we know, and the translator (`larp-shader`, 187k lines
against our 87k) is where the new material is.

**Licence.** `GPL-3.0-or-later` in the workspace, `LICENSE` is GPL-3.0, no NOTICE file, no per-file headers that differ in
the files read. Code can be adapted into our tree with the source named: this repository, larp-frontier, and the original
that a file names (several say "ported from" another tree). Third parties: libdeflate (MIT), libopus (BSD-3), RenoDX parts
(MIT). **Not importable whatever the licence:** everything keyed by title program (`emit/by_hash/`, `emit/sites/table/`,
`hot4k`, `tune_table_entries`) and the replacement shaders. They hold title hashes, offsets and derived text. The mechanism
can be written again and the lists made from our own facts, outside Git.

**What is worth taking.** No item here is proven to shorten our frame. Their tree publishes no card time for an RTX 40, only
frame rates of an RTX 5090. The candidates come from reading what each side does on the programs that are heaviest in our
own recorded frame. The three that look best:

1. Our table of element strides lies in PC memory and shaders read it across the bus. Theirs lies in card memory. A replay
   option that exists already can test it with no build.
2. When we translate a 64-lane console program into two 32-lane waves by leaving its early-outs out, a wave with no lane left
   walks the whole program. Theirs ends it, as the console does. Programs on their list for this are about 3 ms of our card
   time a frame.
3. The guard of the legacy multiply costs us about 1 ms (measured by us). Theirs keeps it only where an infinity or a NaN
   can come from.

**A warning from their players.** On an RTX 4070 SUPER at 1440p with frame generation off, one player reports 45 to 46 fps
on v0.6.3 and 32 to 37 fps on v0.7 and v0.8 (issues 267 and 413, screenshots looked at; other settings and a standing
camera, so not comparable with our runs). Their 0.7 and 0.8 performance defaults were tuned on RTX 50 and must not be taken
on trust. What existed in v0.6.3 already is marked below.

## Import candidates by priority

Card time is per title frame. "Weight" is what the programs concerned cost in our last ranking (recording `r1219b`, two
title frames, about 26 ms of card each), so it is a ceiling and not a forecast.

| # | What | Expected gain for us | Effort | Risk | In v0.6.3 |
|---|---|---|---|---|---|
| 1 | Element-stride table in card memory | unknown; perhaps 0.1 to 0.5 ms | small | none to the three rules; 24 MB of VRAM | yes |
| 2 | A dead wave leaves at the console's early-out | unknown; weight 2 to 3 ms | medium | low, closer to the console | yes |
| 3 | Legacy-multiply guard kept only behind an exception source | up to about 1 ms | medium to large | wrong picture if the proof is loose | yes |
| 4 | Table constants as true constant buffers with a row offset | unknown | medium | low; new root signatures | yes |
| 5 | Fewer group barriers between the two halves of a wave | unknown; measure ours first | small, then large | low if each cut is proven | partly |
| 6 | Lane pairs chosen per program | unknown; weight about 0.9 ms | medium | our global form lost foliage | yes |
| 7 | The alias pool owned by the card | part of the 0.4 to 1 ms of compares | medium | rules 1 and 2 if a CPU access exists | yes |
| 8 | Native 16-bit float arithmetic | unknown | medium | rounding must be proven | yes |
| 9 | Wave-wide skip of costly select arms | unknown | medium | low | no |
| C1 | Depth bias times 256 where 16-bit depth is hosted as 24-bit | picture | small | low | no |
| C2 | A failed mip growth repaired by the next one | picture | small | low | no |
| C3 | Ray-tile sort: three translator faults | picture (sky) | medium | low | yes |
| C4 | A constant view mark for buffers picked from the heap | correctness | small to medium | low | no (open PR) |
| C5 | Guard of the title's record sets at 16-bit overflow | crash in long sessions | medium | patch of the title | yes |
| C6 | Title pools: headroom and high-water marks | crash in long sessions | small each | patch of the title | partly |
| C7 | Sound held on dry input, rumble zeroed at exit | audio, input | small | low | yes (sound) |
| C8 | Title watchdog fed during pipeline waits, ray loop cap | false watchdog end, device lost | small | low | yes |
| S1 | NVIDIA shader heap and shader cache size per executable | stutter, long sessions | small | driver profile write | yes |
| S2 | Translator hash by tokens; profile retrained | rebuild time; CPU only | small to medium | none | yes (hash) |

Order proposed: 1 and 5 in the replay first (no code), then C1, C2 and C7 (small), then 2 and C3 together (same files, one
retranslation), then 3, 4 and C4. A change of `victory-shader` retranslates everything, so 2, 3, 4, 8, 9, C3 and C4 should be
gathered into as few commits as possible.

## Details: card time

### 1. The element-stride table lies in PC memory [code]

- **Theirs:** `crates/larp-gpu/src/descriptor/host.rs:1093-1112` asks for a CPU-visible buffer in card memory first
  (`card_mapped_buffer`) and falls back to an upload heap. The comment says why: read by shaders, only written by the CPU.
  The upstream snapshot of 5/12 does the same. Our earlier reviews missed it.
- **Ours:** `crates/victory-gpu/src/descriptor/host.rs:400-412` makes it with `host.upload_buffer`, an upload heap, 24 MiB,
  one per view heap. Every program that picks a buffer by a computed heap index loads its stride from there
  (`victory-shader/src/emit/lower/descriptors.rs:495-560`, `lower/memory.rs:865`, `lower/buffer.rs:787`), before the load
  that needs it.
- **Gain:** unknown. The bytes are few; the cost is latency. If one program in ten of the roughly 2,600 dispatches of a frame
  waits once for an uncached read of about 1.5 microseconds, that is 0.4 ms. Both figures are guesses.
- **Test with no build:** `victory replay <capture> --buffers gpuup --only-buffers "name=element strides"` against the
  unchanged frame, on `r1219b`. The old arm that moved all buffers was over the VRAM budget and does not answer this.
- **Change:** use `mapped_card_buffer` (`host/memory_pools.rs`) with the upload heap as fall back. The CPU side only stores
  (`descriptor/host/buffers.rs`, `write_stride`), so write-combined memory is fine; check that nothing reads it back.
- **Same class:** the table and index of the ray tracing instances, `rt/instance_index.rs:225`, also an upload heap. Theirs
  keeps it in card memory (`LARP_RT_LIVE_CACHE`, on) [agent]. Only matters with ray tracing on.
- **Memory rules:** no title byte moves. Effort small. Depends on nothing.

### 2. A wave with no lane left walks the whole program [code]

- **What:** the console jumps out when no lane of its 64 is left. To let two host waves of 32 meet at group barriers, both
  trees translate many such programs with those jumps left out. The wave then runs everything with its lanes masked: scalar
  loads at offsets the console never uses, group barriers, and loops that nothing ends but the translation's limit of 4,096
  passes.
- **Theirs:** `emit/lower.rs:9845-10040` puts the exit back: the two halves tell each other through shared memory whether any
  lane is left, and a dead wave ends at an early-out, or loads and stores nothing behind a skip. It is used for a list of
  about 60 programs (`by_hash/stripped_gone.rs`), chosen after faults, not for speed. No time is given.
- **Ours:** the forms "without early-outs" and "without skips" (`emit/mod.rs:1745-1760`) emit the program with no exit. Only
  the paired form puts it back (`with_early_exits`, `emit/lower/flow.rs:90-122`, `VICTORY_PAIRED_EARLY_EXIT`), and the paired
  form is off (`VICTORY_PAIRED_LANES=0`). The comment above that switch already says that most of the time of a screen-wide
  program went to tiles with no work. `VICTORY_EMPTY_EXEC_SKIP` and `VICTORY_LOOP_LANE_EXIT` cover loops that never end, not
  the plain walk.
- **Weight:** programs of their list are 5.9 ms of the 21.7 ms listed in our ranking of two frames, so about 3.0 ms a frame.
  Among them are our heaviest decal classification (1.3 ms a frame), the tiled volumetrics (0.6), a tiled shadow pass (0.34)
  and the tree culling (0.27). This overlaps with item 6: theirs makes the volumetrics and the tree
  culling as lane pairs instead, so about 2.1 ms is left for this item alone. The gain is the share of that spent in dead
  waves, which nobody has measured.
- **Doubt:** which form our translator picks for each of them was not logged; the static census (6 barriers and one wave
  operation in the decal program) fits the stripped form. `VICTORY_WAVE_WHY` says it.
- **Risk:** low. It is nearer to the console. A group of several console waves needs their care: a wave may end only where
  the others do not wait for it.
- **Test:** `victory replay --retranslate` on `r1219b`, same picture expected. **Files:** `victory-shader/src/ir.rs`,
  `emit/mod.rs`, `emit/lower/flow.rs`, `emit/lower/exchange.rs`. Effort medium. No list of programs is needed if the rule is
  general.

### 3. The legacy-multiply guard, only where an exception can arise [code]

- **What:** the console's legacy multiply gives 0 for 0 times infinity or NaN. The guard costs four operations a multiply.
- **Theirs:** `emit/bitcode/opt/flm3.rs:158-335` and `:2406-2590`. A value counts as able to be infinite or NaN when a
  division, a reciprocal, a logarithm, an exponent, a square root of something that may be negative, a narrowing or such a
  constant feeds it. Loads and the overflow of sums and products count as finite. The guard goes where neither operand is
  tainted. Programs where that was wrong are on a list of their own.
- **Ours:** all or nothing. `VICTORY_LEGACY_MUL_PLAIN` measured -0.9 to -1.04 ms in the replay and -1.15 ms live, and plants
  vanished. The proven form reached 24 % of the multiplies and gave 0.
- **Gain:** between 0 and about 1 ms. **It is not exact**: a loaded infinity passes. Our tools for that exist
  (`VICTORY_LEGACY_MUL_WATCH`, `VICTORY_SHADER_CENSUS`): run the watch, keep the guard in every program where it fires, look at
  the video once.
- **Do not take:** `LARP_FLM3_FAST` and `LARP_FAST_FP=full` (0.8), which let the driver reorder floats.
- **Files:** `emit/bitcode/opt*`, the multiply in `emit/lower/alu_helpers.rs`. Effort medium to large.

### 4. Table constants as true constant buffers [code]

- **Theirs:** `emit/shader.rs:33-48`, `emit/lower.rs:5272-5470` and `:13573-13620`; bound in `larp-gpu/src/draw.rs:3140-3146`.
  A table's constant buffer becomes a root constant buffer at the address rounded down to 256 bytes, and the rest goes along
  as a row number in a root constant. Up to 8 in a compute program, up to 4 in a pixel program on NVIDIA.
- **Ours:** `VICTORY_ROOT_CBV=1` promotes them to root shader resources read dword by dword
  (`emit/lower/memory.rs:983-993`, `:1112-1155`). That was chosen for CPU time and 4-byte alignment. The card cost of raw
  loads against the constant cache was never measured.
- **Gain:** unknown, no number of theirs. **Risk:** same bytes at the same addresses, so the memory rules hold. An address that
  is not on 16 bytes keeps today's path.
- **Files:** `emit/shader.rs`, `emit/lower/memory.rs`, `pipeline/host.rs`, `draw/bind.rs`, and the replay must rewrite the
  type of the root parameter to test it. Effort medium.

### 5. Group barriers between the two halves of a console wave [code]

- **Theirs:** `emit/bitcode/d2.rs` (since 0.6) and `opt/wavec_barriers.rs` (0.8, seven passes) remove barriers by looking at
  which shared dwords each side really touches, hoist exchanges out of loops and share them.
- **Ours:** `VICTORY_SHADER_HOT` does part of that and is off: 5,361 group barriers became 3,414 by count. It was measured once
  (-0.07 ms, tried.md) on `rec1203`, a capture of the period whose card verdicts are void.
- **First step, no code:** replay `r1219b` with `VICTORY_SHADER_HOT=22` and `=1`. One tiled volumetric program holds 145 barriers
  and two raster classification programs hold more than 400 each. If that is flat again, leave their passes alone.
- Effort small for the test, large for the port.

### 6. Lane pairs, chosen per program [code]

- **What:** one host thread carries two console lanes, so a host wave of 32 is the whole console wave and needs no barrier.
- **Theirs:** a list of 26 programs (`by_hash/whole.rs`, `by_hash/tiled_shadow_pairs.rs`), measured one by one. It includes
  the tiled volumetrics and the tree culling. Programs that then need too many registers are left out by name. For the tiled
  shadows the reason was the picture: blocks of 16 x 16 on RTX 40 and 50.
- **Ours:** the paired form exists, on for all programs or for none (`VICTORY_PAIRED_REFUSAL=1` uses it only where nothing else
  translates). On for all, foliage and hair vanished and the hair shadow mask took 2.24 ms (findings, 30/11).
- **Proposal:** a list in the title facts, filled by timing each heavy program both ways in the replay. The fault that lost
  the foliage has to be understood first or the culling programs kept off the list. Effort medium, gain unknown.

### 7. The alias pool owned by the card [code for the claim, agent for the call sites]

- **Theirs:** `regions.rs:215-242`: the reservation of the alias pool is recognised when it is made, and its host copies are
  never refreshed, compared or landed. They say this removed 128 MB a frame of their own traffic.
- **Ours:** `inplace.rs:791` knows the pool (`is_pool_reserve`) and only `lazy/aliased.rs:186` asks. `VICTORY_LAZY_POOL_RESERVED`
  took half of what we fetched from there (29.2 to 14.8 MB a frame). `shadow/copy_back.rs` still declares pool ranges, so
  they are compared.
- **First step:** count the compared pieces and bytes that lie in the pool. If it is a small share of the compares (0.4 ms a
  frame of card in the last ranking, up to 1 ms in others), stop there.
- **Risk:** rules 1 and 2 if the title's CPU ever touches those bytes. Our own note in `xmem.rs` says it does not, and an
  access is counted today. Effort medium.

### 8. Native 16-bit floats [code]

- **Theirs:** sums, differences and products of halves run as real 16-bit operations where the card has them
  (`emit/lower.rs:17557`), and other results are narrowed on the bits in fewer operations (`:8894`).
- **Ours:** all in 32 bits, narrowed by the host's conversion and stepped toward zero (`emit/lower/alu_helpers.rs:95-119`).
  The console rounds to nearest; our exact form (`VICTORY_F16_NEAREST`) is off because it adds instructions. The native form
  would be exact and shorter at once, so this is also a small correctness gain.
- Gain unknown; first count how many 16-bit operations the heavy programs have. Effort medium.

### 9. A wave-wide skip of costly select arms [code]

- **Theirs:** `emit/bitcode/opt/guarded.rs:1-200` puts a "does any lane need this" test around long chains and explicit-level
  texture reads whose result a select may throw away. Compute only, NVIDIA only, since 0.8. No time is given, and a similar
  change in another fork was taken back.
- **Ours:** nothing on selects (`EXEC_LOAD_SKIPS` and `EMPTY_EXEC_SKIP` work on lane masks). Gain unknown, exact, medium.
  Last of this list.

## Details: correctness

### C1. Depth bias of 16-bit depth with stencil [code]

Our host has no 16-bit depth with stencil, so `resource/layout.rs:329-335` makes it 24-bit. The constant bias is copied as
it is (`pipeline/pieces.rs:1863`, and `pipeline/host.rs` for whole descriptions). One step of it is 2^-16 on the console and
2^-24 on that host format, so the bias is 256 times too weak. The comment above `depth_bias` in
`victory-shader/src/native/pieces.rs:244-255` argues that the integer carries over for any format; that holds only when the
host format is the same. Theirs multiplies by 256 (`pipeline/host.rs:165-188`) and says it removed rings in headlight
shadows. **Unknown:** whether the title uses a constant bias with that format in what we draw. Small; the pipelines
concerned are made again.

### C2. A mip growth that failed is never repaired [code]

`victory-gpu/src/mips.rs`: `open_change` sets `r.target = first` before anything has landed. If a piece is missing,
`complete` returns and keeps the old texture, which is right, but the target stays. The next growth asks only for the levels
below that target (`set_levels`), finds that the texture shown lacks the levels between, and returns again. The texture stays
blurred until the title drops levels. Theirs asks for the whole suffix again for volumes and accepts a complete read as a
repair for 2D (`mips.rs:1162-1208`, with a test). No failed growth was found in the run logs searched, so this is a real hole
of unknown frequency. Small.

### C3. The ray-tile sort [code for the three patterns]

Their v0.6.3 notes say black bars and blotches in the sky on RTX 20, 30 and 40 came from the translation of a ray-tile radix
sort and its sibling, and fix three things. All three patterns are in ours, and both programs run in our recorded frame:

- the scan after a loop that lanes leave at different times used wave operations; it now goes through shared memory. Ours
  has no such rule;
- a loop that reaches its iteration limit ended the program; it now leaves through the loop's own exit. Ours ends the program
  (`emit/lower/flow.rs:138`, `abort_block`);
- shared memory accessed past the program's allocation now reads 0 and drops writes. Ours takes addresses as in bounds
  (`emit/lower/lds_ops.rs:137`), and the translator's own exchange dwords lie right behind the allocation.

Our bug journal has no such picture on record, so the symptom may not show here. The last two are right in general. Test: dump
the output of the sort in the replay with and without. Medium, one retranslation, natural to do with item 2.

### C4. A heap-picked buffer read as constants when the slot is not one [code]

`emit/lower/memory.rs:878-930`: when the stride word of the slot is 0 we read it as a constant buffer. The word is 0 for
constants and also for textures and empty slots (`descriptor/host/view_words.rs:117-126`). Their open PR 541 reports a lost
device on an AMD card and adds a mark for real constant views. No evidence on NVIDIA. Small to medium, retranslation.

### C5 and C6. Record sets and pools of the title [agent; idea only]

Theirs patches the title in memory: a guard where a record set's 16-bit capacity overflows
(`larp-hle/src/recguard.rs`), more room in a 32-byte GPU record pool and in the job contexts, and an empty element pool that
returns nothing instead of trapping. Ours only grows the 48-byte pool (`apps/victory/src/record_room.rs`). These would matter
after an hour or more of play. Do not port on their word: confirm each in the title's code with the decompiler, log the
high-water marks first, and keep every address in the title facts. There is also a patch for the order of water disturbances
(flicker of foam); same treatment.

**Found on our side while comparing [code]:** the bundled `title.toml` lacks the keys of the range lock and of the record
pool, so a player without the private title folder runs without them, and `scripts/title-facts.txt` does not list the pool.

### C7. Sound and rumble

- [code] `victory-hle/src/modules/audio.rs:748-780`: when both input buffers are empty the decoder flushes its tail and marks
  the voice as ended. If the title is only late by a few milliseconds, that is a seam. Theirs holds for 300 ms and decodes
  60 ms ahead (`larp-hle/src/modules/audio.rs:744-760`, defaults read; how well it works was not checked). The hold is small, the whole is medium.
- [code] `modules/lifecycle.rs:610-625` ends the process without stopping the rumble motors. Small.

### C8. Waits and loops [code]

- The title's 30 second watchdog is fed by a thread of its own while pipelines are made there (`pipeline/make.rs:1130-1177`); ours feeds it only
  in an opt-in wait (`title_races.rs:171-193`).
- Their ray query loop stops after 4,095 steps (`emit/rayquery.rs:39`); ours has no limit (`emit/rayquery.rs:307`). It turns a
  lost device into a wrong pixel. Retranslation of ray programs only.

## Details: stutter, start and builds [agent]

- **S1.** Theirs writes two NVIDIA profile settings for its executable (`apps/larp/src/nvprofile.rs`): the shader disk cache
  size, and the "shader heap" size of 1 to 2 GB. Their claim: the default 512 MB fills after about 2,200 compute and ray
  pipelines and then the device is lost. We only advise the first in `docs/measuring.md`. The code to write a profile exists
  in `apps/victory/src/smooth_motion.rs`. First log both values at start and see how many pipelines a long session makes.
- **S2.** Their translator's identity is a hash of its source by tokens, so a comment does not retranslate everything; ours
  hashes raw bytes and `Cargo.lock` (`victory-gpu/build.rs:20-46`). Separately, our profile for the optimised build was
  recorded on 4/12 and `scripts/pgo.sh` never empties its raw folder: retrain it. That is CPU time, worth little in frame.
- Direct mouse camera instead of a simulated stick (`mousehook.rs`), 5.1 side channels mapped to the rear, a launcher button
  for the page file, save backups: useful to players, medium, no effect on the frame.

## Larger projects, not now

- **The title's graphics heap fed into card memory as the only copy** (`heapfeed.rs`, `shadow.rs:2705-2760`) [agent]. It would
  remove compares and refreshes there: 0.7 to 1.2 ms of card as a bound. It is the same goal as our native memory work, and
  touches all three rules. Large.
- **Compaction of ray structures we build again from the title's data** [agent]: 45 to 75 MB of VRAM. Large.

## Already here

Range lock of the title, fence wait parked on its value, record pool of 48 bytes, timers and thread classes, mesh programs
folded into 32 lanes (theirs adds programs with a count known late), handles hoisted, argument clamps proven or batched, mips
on demand, capacity of the pools, texture heap, depth pyramid programs waited for, cube array and rounded point sample rules,
sun tile packing, submerged volume columns, resident budget switch. Their fixes for negated or fused multiply-add do not apply:
ours keeps `mac` and `mad` as a product and a sum (`emit/lower/valu.rs:716-756`), which their notes call the safe form.

Note a difference of policy: theirs turned `HEAP_PASS_CLAIM` off in v0.6.3 because of tree flicker with frame generation. Ours
has `VICTORY_HEAP_PASS_CLAIM=1`. If foliage flickers here, try that one early.

## Refused

| What | Why |
|---|---|
| Lower internal resolution, volumetrics, hair, distances and presets below the console | lowers the picture |
| Frame generation, its pacing and its fixes | not a gain by our rule |
| Fast-math floats (`FLM3_FAST`, `FAST_FP`) | not exact; their own notes report black patches from a neighbour of it |
| Register, layout and spill tables (`blackwell_*`, `hot4k`, `sm120_picks`, `tune_table`) | measured on RTX 50 compiles only, and keyed by title hash |
| Fast clears and known-zero tracking | serve only the discards of their alias pool |
| Moving title barriers, deep barriers, joined copy barriers | they turned them off for flicker; our bound for all of ours is 0.6 ms |
| 2 MB pages, fat LTO, builds for one CPU | CPU only; their own notes report +3.0 ms with fat LTO on one CPU |
| Asynchronous builds and compute | off in theirs, measured worse in ours |
| Full-table promotion of static views (0.8) | no number, new in the release that players call slower |
| Ray Reconstruction | about 14,000 lines, no time given, open faults with black patches |
| Recompiled title modules | measured 0.39 ms worse by them, off |
| Faster inflate, native opus | under 0.1 ms, see tried.md |
| Their shipped lists and replacement shaders | title-derived (asset policy) |

## What was read, and what was not

- **Git:** 12 commits over all refs, 7 on main, v0.6.0 to v0.8.1. The history is squashed: one commit is a release, so no
  change has a commit of its own and "since 0.6.3" is the finest date there is.
- **Files:** 1,504 tracked. All were compared by script against our tree and four forks. By eye: the translator's emitter and
  passes, barriers, descriptors, memory and mips, ray tracing, audio, input, pipelines and launcher in the parts named here.
  Most of the 305,000 new lines were not read line by line.
- **GitHub:** 7 releases, 81 pull requests listed and 47 diffs read, 497 issues listed and about 60 read.
- **Not read:** the in-game menu crate, most tests, Wine and Linux paths, AMD and Intel paths beyond what a candidate needed,
  the desktop launcher's interface, larp-frontier itself (another server).
- **Not verified:**
  - any gain on our card: no replay was run;
  - which translation form ours picks for each heavy program (item 2);
  - whether the title uses a constant bias with 16-bit depth and stencil (C1);
  - how often a mip growth fails (C2), and whether the sky fault ever shows here (C3);
  - everything marked [agent], in particular C5, C6 and S1;
  - their claims about hardware, the driver and frame rates.
