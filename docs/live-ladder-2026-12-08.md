# Live experimental ladder — 2026-12-08

Owner-authorized diagnostic round. Same Thin LTO + PGO test binary, save seed,
runner path and requested Series X / 1440p / DLSS Performance M / LOD 1 / FG off.
The pipeline library was copied; other derived caches were shared. No player
executable or save was replaced. Old PGO counters with incompatible control
flow were discarded by the compiler. No elevated display or CPU trace.

| Capture (under profile) | Runtime candidates | Frames | p50 ms | p95 ms | p99 ms | >100 ms | Commit GiB | VRAM GiB | Max drops/frame sample |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| ladder-baseline-1208-2051 | none | 165 | 184.2 | 235.2 | 247.8 | 164 | 23.81 | 7.02 | 307.5 |
| ladder-all-1208-2057 | 12 | 1006 | 29.2 | 39.7 | 48.6 | 1 | 22.23 | 7.05 | 236.9 |
| ladder-memory-1208-2101 | 7 | 1062 | 27.7 | 37.9 | 49.7 | 0 | 22.23 | 7.15 | 206.3 |

All three windows cover 30 seconds with QPC intervals, 29–30 foreground
samples and 34–37 seconds after input-publication acknowledgement. They
are rendered-world diagnostics, **not qualified controllable-gameplay A/B**:
draw counts and pad publication also occur during cinematics; independent
camera response was not established. All have persistent dropped work despite
zero pending pipelines in the measured windows. No candidate is promoted.
The original invalid attempt (ladder-baseline-1208-2048) had no complete
window; a single low draw sample aborted settling. Retention now tolerates
one low sample but revokes after two. An actual control-state or camera-response
qualification remains necessary before using the gate as a benchmark.

The 12-candidate arm enabled BCPACK_AVX2, DEPTH_ONLY_PIPELINE_WAIT,
PIPELINE_WORKER_ECOQOS, ROOT_SIGNATURE_STRUCTURAL, SHADOW_IDLE_BATCH,
CARD_FILL_IDLE_TRIM, TEXTURE_VIRGIN_LEAN, MIPS_STAGING_POOL, MIPS_COMPACT,
TEXTURE_AT_CACHE, POOL_FENCED_SWEEP and PIPELINE_IDLE_S=30 (VICTORY_ prefix).
The 7-candidate arm retained SHADOW_IDLE_BATCH, CARD_FILL_IDLE_TRIM,
TEXTURE_VIRGIN_LEAN, MIPS_STAGING_POOL, MIPS_COMPACT, POOL_FENCED_SWEEP and
PIPELINE_IDLE_S=30. This arm has the best observed p50/p95 and zero >100 ms
intervals, but its p99 is 1.1 ms worse than the 12-candidate arm, and it
started with more available RAM. Neither the individual benefit nor regression
of any switch is established. Keep existing launcher defaults unchanged.

Pages input/sec averages: 11372.9, 5618.0 and 1669.7 respectively. The baseline
had severe paging, slow ExecuteCommandLists/CreateHeap and list/streaming
phases. These are observations, not a causal attribution. Prior warmed
captures differ in data paths, memory, workload and measurement timing.

The all-15 attempt (ladder-all-1208-2054) did not launch gameplay. The new
shader configuration required 7130 pipelines; progress reached 250 at
118 seconds and the owned preload was stopped at 185 seconds. This is slow
preparation, not a proven deadlock. SHADER_EXACT and SHADER_CFG need warm
cache qualification; STATIC_SAMPLER_PRIME needs verified learned inventory,
prime and reuse evidence. Fat LTO + PGO is a separate build-profile candidate
and was not measured. No negative runtime verdict is assigned to these.

The authorized rolling-baseline rules now live in AGENTS.md. Raw captures,
screenshots, preload logs and runner artifacts remain outside Git. No displayed
frame p95/p99 claim is made. The native p95 target remains 16.67 ms.

## Local player trial

After the diagnostic round the owner requested a playable executable with the
best observed combination. The seven-candidate memory arm is enabled in the
launcher defaults for this trial; all earlier defaults are retained. This
does not promote these switches to a measured, qualified baseline. The five
additional switches from the twelve-candidate arm, the three cache-sensitive
switches, and fat LTO remain experimental. The player controls the camera;
the capture-only input trigger is not enabled in ordinary play. Preserve the
previous executable, symbols and launcher defaults for rollback. The manual
trial must establish camera control and inspect visual fidelity before any
performance verdict.

### Player trial rollback

Two ordinary launcher starts with the seven-candidate build failed at the
title's startup watchdog. Flight traces ended presentation at 3.66 and
4.14 seconds after their clock origin; the corresponding crash dumps were
taken at 33.04 and 34.03 seconds. Both runs ended with a null write in the
known watchdog handler. The user panel had FG 2x, preset E and LOD 0.75,
unlike the native diagnostic ladder. Thus the watchdog termination is
identified, but the initiating stall and its relation to individual switches
or the newer binary are not established. Keep the watchdog enabled.

The exact previous player EXE, PDB and defaults were restored from the
pre-trial backup and verified by hashes. The failed candidate and crash
evidence are retained outside the tree. No save or graphics preference
was modified. Do not promote this candidate or claim a startup fix until
the restored player build and a controlled reproduction have been checked.

### Startup revalidation

The archived candidate was exercised without rebuilding, with the player's
actual Series X / 1440p / Performance E / LOD 0.75 / FG 2x / Reflex Boost
preset and a copied save. The following two captures used the same runner
path and executable, with the seven memory candidates explicitly off/on:

| Capture | Candidates | Frames | p50 ms | p95 ms | p99 ms | Commit GiB | VRAM GiB |
|---|---|---:|---:|---:|---:|---:|---:|
| startup-off-1208-2158 | off | 752 | 26.3 | 35.0 | 43.6 | 23.9 | 8.2 |
| startup-on-1208-2200 | on | 705 | 28.2 | 37.3 | 43.1 | 22.7 | 7.5 |

Both reached rendered-world scenes, passed the startup watchdog horizon,
and reported no crash or completed freeze in the capture report. The on arm
reported 1062 SDK presentations for 531 base presents in the measured
window; this is not independent display scanout evidence. Its final picture
was reviewed. Different pipeline preparation, scene workload and camera
control limitations prevent a causal performance or complete fidelity verdict.

A further trial used the exact installed executable path, ordinary launcher
preload, ordinary memory cleanup and saved panel settings, with all seven
candidates on and copied data. Archived flight dumps independently show
presentations at 20.009, 50.009 and 80.015 seconds, the last with dump time
80.262 seconds. No crash dump was produced. The probe's first enumeration
missed the late final dump and conservatively rolled back; offline review
of the complete archived file established the missed evidence. The same
candidate and symbols were then reinstalled, with the seven candidate
defaults, verified against the archived files. The previous binary and
defaults remain backed up. No new executable was built or source-level
startup fix claimed: the earlier hang did not reproduce in these runs.
Cache state, scripted input, copied data and intermittent timing remain
possible differences; the original initiating stall is unresolved. Keep
the watchdog enabled and preserve any further failure evidence.
