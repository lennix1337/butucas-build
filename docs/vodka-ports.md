# VODKA performance port audit (2026-12-08)

Source: GPL-3.0-or-later VODKA, skuza-oss/vodka, revision `aea66b5`.
The ports preserve the local resource lifetime, queue order and rendering semantics.
No third-party performance number is a measurement of this tree.

## Integrated

- Cache the List6 interface on each recording, while preserving the existing
  recording and barrier flush path for every DispatchMesh call.
- Shard the permanent subrender record and view maps; use bounded per-thread
  exact-key caches, with atomic record updates and view contents still refreshed.
- Use one 16-byte load for the matching RT instance lookup entry.
- Make pool reclaim registration transactional: an unpublished resource is
  destroyed before its piece is returned if private-data registration fails.
- Retry failed XMA worker creation rather than caching the caller as a worker.
- Fix dead-call and dead-table remapping in repeated shader optimization.

## Opt-in candidates

| Switch | Scope | Qualification required |
| --- | --- | --- |
| `VICTORY_BCPACK_AVX2=1` | AVX2 lane decoding, scalar fallback for unsupported layouts | Warm throughput and streaming stalls |
| `VICTORY_SHADER_EXACT=1` | Exact integer simplification and restricted raw SRV load coalescing | DXIL validation, GPU replay and image equivalence |
| `VICTORY_STATIC_SAMPLER_PRIME=1` | Deterministic NVIDIA sampler registration and namespaced PSO cache | Two fresh process starts, cache reuse and image equivalence |
| `VICTORY_STATIC_SAMPLER_INVENTORY=<absolute external file>` | Persistent learned effective descriptors, capped at 256; unknown entries bypass the library | Required for sampler priming |
| `VICTORY_DEPTH_ONLY_PIPELINE_WAIT=1` | Shared bounded deadline for depth-only pipelines | Shadow correctness and startup stalls |
| `VICTORY_PIPELINE_WORKER_ECOQOS=1` | Disable execution-speed throttling for PSO workers | Startup and frame-time measurement |
| `scripts/pgo.sh use-fat` | Fat LTO using existing PGO data, separate output | Build cost and warm A/B performance |

The opt-in candidates do not change the normal launch preset. The sampler
inventory is generated locally, outside the repository, rather than copied from
another project's title-derived data. Missing or failed priming cannot admit a
pipeline into the library. The exact shader bit participates in cache identity.

## Offline measurement

One release-mode run of the existing synthetic BCPack throughput benchmark
per switch value, on the local host, 16,384 blocks and 40 decodes per format:

| Format | Scalar MB/s | AVX2 MB/s |
| --- | ---: | ---: |
| BC1 | 108.2 | 106.5 |
| BC4 | 86.3 | 107.6 |
| BC7 | 84.7 | 101.6 |

Both benchmark runs succeeded, and the separate AVX2/scalar differential
test covers supported layouts and malformed streams. These are synthetic
throughput results, not measurements of streaming stalls, FPS, or VRAM.

## Not transplanted

The reusable pools already cover much of ownedslab; a monotonic slab can pin
holes. sweepfree is not a substitute for this tree's queued-inclusive retirement.
placeline and sendprep need a proof of GPU VA custody and submission dependency
closure respectively. Smaller heaps need a fragmentation census. Working-set
trimming is not private commit reclamation and can increase paging. A second
XMA worker needs proof of cross-context buffer ownership. General float/FP16
rewrites, RT build flags, and alternative sharpening were not established as
exact, beneficial improvements for the fixed visual preset. Existing local
water precision guards, root caching, and audio scratch reuse were retained.

# VODKA v0.7.7 audit (2026-12-19)

Source: skuza-oss/vodka `6a4f304`, the 292 commits after `aea66b5`, read for
memory, frame time and correctness. Compiled and reviewed here; not run in the
title when the table was written, so every saving in it is arithmetic, not a measurement. VODKA's own
figure (RTX 3070: median card memory 6,572 to 5,655 MB) compares v0.7.7 with
its v0.7.6 and does not carry over: most of what it cut is memory this tree
never held.

## Ported, on by default

| What | Source | Expected | Off with |
| --- | --- | --- | --- |
| Heap pages purged after 200 ms, blocks committed as used | `ec760fe` | 0.1 to 0.4 GB of commit | `MIMALLOC_PURGE_DELAY=1000`, `MIMALLOC_PAGE_COMMIT_ON_DEMAND=0` |
| Pool pieces reused only when their submission is buried | ownedslab's rule | correctness: closes reuse under a list not sent yet | `VICTORY_POOL_FENCE_STRICT=0` |
| Texture blocks of 32 MiB under a 10 GiB budget | `7132b81` | not computable without a census on such a card; nothing changes at 12 GB | `VICTORY_TEXTURE_BLOCK_MB=64` |
| Stale table of ray-tracing bottom levels retired | `658fe2e` | at most about 300 MB, at a world unload only | `VICTORY_RT_TRIM_STALE_LIVE=0` |
| Idle colour-without-interface textures released | idea of `trim_copies` | 30 to 66 MB after frame generation is turned off | `VICTORY_HUDLESS_IDLE_RELEASE=0` |
| Levels of 16 MiB and more detiled on up to 4 threads | `bcda79b` | 4096x4096 BC7: 2.3 to 1.0-1.3 ms; 8192x8192: 10 to 4.1-4.6 ms (offline, cold); bytes identical | `VICTORY_DETILE_THREADS=0` |
| Draw and dispatch counters sharded | `45c0aaf` | about 0.015 ms | none: same total |
| Secondary sampler LOD bias (word 12) | `f5377c8` | picture: the console's own bias, until now ignored | `VICTORY_SECONDARY_MIP_BIAS=0` |
| Saves written off the title's thread, in call order | `ad61e45` | the disk flushes of a save leave the calling thread | `VICTORY_BACKGROUND_SAVES=0` |
| Damaged heap (0xC0000374) reported without allocating | `7fc23cf` | diagnosis | none |
| No DXGI Alt+Enter on the plain swap chains | `30e05ef` | correctness | none |
| Read-ahead staging ceiling by installed memory (256 to 96, 64 or 32 MiB) | yes | at most 160 to 192 MB of the peak while loading | `VICTORY_MEM_RIGHTSIZE=0` |
| Ray tracing tiles in heaps of 4 MiB | `heaps.rs` | VODKA says some 90 MB of card memory; not measured here | `VICTORY_RT_TILE_HEAPS=0` |
| Spare send, scratch and upload memory let go after 15 s unused | own | up to 146 MB of chunks and some of 288 to 408 MB of sends | `VICTORY_MEM_IDLE_TRIM=0` |
| The writable pipeline library mapped, not read into the heap | own | 54 MB of private memory made reclaimable | `VICTORY_LIBRARY_MAP_WRITABLE=0` |
| Stacks of 8 MiB (pipelines) and 12 MiB (offline translation), reserved only | yes | no stack overflow on a deep program | `VICTORY_WORKER_STACK_MB=0` |
| A clear of title addresses no view reaches returns at once | `empty_clear` | not predicted | none: same result |
| Power-throttling opt-outs asked one by one when the joint call fails | yes | correctness | none |
| Rows of a texture not shown yet: left empty, not an abort | yes | no crash; why it is not shown is not traced | none |
| Audio decoding on a worker | own switch | 0.06 ms of p95, predicted | `VICTORY_APU_ASYNC=0` |

`VICTORY_ALIAS_CENSUS=1` (diagnostic, off) prints every 10 s the bytes of the
host copies of targets against the distinct physical title pages under them.

## Refused, and why

- **Alias pool** (`poolheap.rs`, sharing memory between targets the title aliases;
  perhaps 670 MB on an 8 GB card by VODKA's Series S ratio): VODKA turns it off
  from 10 GiB up, and its proof rests on undefined-layout barriers that this
  tree does not keep. The census above decides; under 500 MB it is not worth it.
  It was taken on 19/12 and read on 22/12: counted by 64 KiB title page, an estimate of up to about
  1,000 MiB on Series X, 550 on Series S, which neither refutes it nor shows 500. Still wanted: overlaps
  by byte range with the formats and lifetimes that allow sharing, then the proof of the barriers
  ([findings-ram-2026-12-22.md](findings-ram-2026-12-22.md), row 1).
- **Copy slabs, Bind spare caps, shared constant pool, least-memory placement,
  heap release outside the lock, optional-copy admission**: the pools here do it,
  or the waste they cure (constant slabs pinned per list) does not exist here.
- **0.5 s sparse unmap**: the slack is one spare heap, under 10 MB.
- **Elastic pager, warm page pool, decoded-stream cache**: they hold more memory
  (the cache 192 to 768 MB); the pager here gives pages back at once.
- **Driver shader-cache trim and warm map**: the driver's files hold about 1 MB
  resident here, and no log shows the stall it cures.
- **Prebuilt bottom-level compaction**: 25 to 40 MB against a table rebuild on
  every landing and an unsettled address lifetime.
- **Pressure level 4 and the adaptive mip limit**: they lower the picture.
- **Draw, descriptor, list and barrier waves**: aimed at structures this tree does
  not have, already present in another form, or under 0.003 ms of frame each.
- **Promoted root bindings for buffer views**: every translation made anew and a
  changed interface; first count constant-offset raw view entries a frame.
- **Shader passes** (control-flow simplification, diamond folding): VODKA reverted
  its own wave (`d29b40a`); no gain predicted on NVIDIA.
- **Radeon, Intel and Wine items, title hashes and offsets**: outside this tree's scope
  or its asset policy. Replacement shaders are title-derived and stay outside Git; what
  was corrected in how they are compiled is below.
- **The copy-queue lifetime fix** (`a446760`): the function it repairs does not exist here.
- **Bottom levels left without `PREFER_FAST_TRACE`**: its figure is 1.47 times the bytes with the
  flag. The flag is kept here for its trace speed; the trade was not measured.
- **Features not taken, unasked**: limiter advisor, HDR picture settings, photo mode
  export, adaptive triggers, shareable profiles, per-stick curves.

## Ray tracing corrections made while looking for the card fault

| What | Source | Off with |
| --- | --- | --- |
| A quantised vertex, or an instance transform, that is no number or past 1e10 is an inactive triangle or no instance | `05788f5` | none: such a build is undefined |
| An instance whose bottom level the card has not built yet takes the one before it, else none (`rt/marks.rs`) | own | none |
| A prebuilt bottom level built again goes to a new range; the old one stands while a top level names it | own | `VICTORY_RT_REHYDRATE_ASIDE=0` |
| An update asks for no compacted size and leaves `ALLOW_COMPACTION` off (NVIDIA) | `resolved_build_flags` | `VICTORY_RT_UPDATE_PLAIN=0` |
| The stride word of a slot says when its view is a structure | own | none |
| Replacement programs read the null slot of this heap (999999), not the fork's (606782), which is a live slot here | own | recompile the set |

None of these cured the fault. Its cause was a build dropped because a later list had been translated
first ([findings](findings-rt60-2026-12-19.md)); corrected with `VICTORY_RT_BUILD_BEHIND`. The skip was
this tree's own, in `main` too; VODKA has none.

## VODKA v0.8.0 and v0.8.1 (read on 2026-12-19, 161 commits after v0.7.7)

| What | Source | Off with |
| --- | --- | --- |
| The pool of draw records may grow to 40,000, and a full one no longer ends the run | `#3802` (sanleesam) | `VICTORY_RECORD_POOL=0` |
| Impulse triggers of Xbox pads, through Windows.Gaming.Input; trigger levels on a DualShock 4's motors; exact stick centre | `#4271` | `VICTORY_TRIGGER_RUMBLE=0` |
| Photos: PNG, and the picture before tone mapping as 32-bit EXR and 16-bit TIFF (F12, the F1 menu, the title's own call) | `#4272` | the two formats are off by default (`VICTORY_PHOTO_EXR`, `VICTORY_PHOTO_TIFF`) |
| Whiter sunlight, at the title's light source | `#4304` (pitxyqq) | off by default (`VICTORY_WHITER_SUNLIGHT`, percent) |
| PS5 Pro quality: Series X with more detail fields | `bc67404` | a console choice (`ps5-pro`); no default |
| One thread reports a lost device, the others wait for it | `166e067`, `03bb7da` | `VICTORY_FAIL_ONCE=0` |
| A failed zlib stream of a file is read again past the file cache | `8824de0` | `VICTORY_DSTORAGE_UNCACHED_RETRY=0` |
| A pager slot rests while a storage read still writes it | `c21b51c` | none |
| The title's own window before any other for the swap chain | `9d732b4` | `VICTORY_TITLE_WINDOW_FIRST=0` |
| Texture footprints kept in a table; mip completions as masks; an XMA run and its sign in one read | `a389ba2`, `a39824e`, `a093b0d` | `VICTORY_FOOTPRINT_CACHE=0` for the first |
| A cube array sampled as one; its size words too (VODKA panics there) | `emit/title_rules.rs` | `VICTORY_CUBE_ARRAYS=0` |
| Point samples rounded as the console does | same | `VICTORY_ROUNDED_POINT_SAMPLES=0` |
| Wave operations of one program's body answered per half wave (less exchange) | same | `VICTORY_LOCAL_WAVE_BODY=0` |
| Volume stores of one program split by owned columns | same | `VICTORY_SUBMERGED_VOLUME_COLUMNS=0` |
| The sun tile code rules, per program | same | `VICTORY_SUN_TILE_PACK=0` |
| The committed hit of a ray query read only behind a hit | `emit/rayquery.rs` | `VICTORY_RT_COMMITTED_GUARD=0` |

Own, found on the way: an unmap of sparse tiles waits for the send thread with async compute off too.

Places in the title's image for the first, the sunlight and the PS5 Pro fields, and the programs the translator rules
name, are keys of the title facts
(`victory_core::title`). Without them each feature is off and says so.

Not taken: the 8 GB card tuning (it lowers the picture), descriptor stage reworks (no such stage here), the worker
scheduling VODKA itself took back, live frame generation on RTX 20 and 30 (it needs a third party's patched DLL; on RTX 40
and 50 the F1 menu already switches it live), RT slabs (4 MiB heaps are here). Copies of placed textures whose title
memory is gone while a slot still shows them: at most 75 MB in the logs kept, too little for the descriptor work it takes.

Seen in the game on 19/12, one short run each, Series X with ray tracing: the whiter sunlight at 100 % (2 hooks, the scene
turns clearly bluer; p50 31.6 ms) and the PS5 Pro profile (46 fields given to the title; p50 36.8 ms). The raw photo
files and the trigger rumble were only compiled; the rumble needs a pad in hand.
