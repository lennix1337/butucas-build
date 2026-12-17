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
