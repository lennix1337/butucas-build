# Long-session private commitment audit (2026-12-08)

Goal: at most 16 GiB Windows process `PrivateUsage`, without a lower graphics
preset, dropped rendering work, early resource reuse or working-set trimming
presented as a memory saving. This target is **not met**.

## Incident and measurement contract

The player's 32-minute session reached 40.1 GiB process commit, 18.3 GiB
working set and approximately 0.7 GiB available physical memory. System commit
reached 49 of 53 GiB. The final slowdown reported p95 89 ms and p99 176.5 ms;
the log ended with device removed (0x887A0005). Over 1.6 million D3D12
allocation failures occurred, principally shared buffers and upload buffers.
This establishes pressure and repeated allocation failure, not the cause of
device removal or the identity of every retained backing allocation.

Capture now has an optional external `MEMORY_SERIES=1` sampler. It pins the
owned executable's PID and creation time, and queries Windows
PROCESS_MEMORY_COUNTERS_EX once per second until the original process exits.
It separates PrivateUsage, commit, peak commit, working set and system
headroom. `VICTORY_RAM_LEDGER=brief` samples title ownership and reservation
origins; `VICTORY_RAM_AUDIT=1` logs DXGI segment accounting, allocator commit,
live/idle capacities and logical resource sizes independently of the heavy
memory census. These categories overlap and must not be added as a total.
Historical standalone D3D12 probes show that the driver charges private
commit for local GPU allocations, including nonresident allocations. Mapped
pipeline-file bytes and BAR addresses are not physical host RAM.

The runner also explicitly disables the nested launcher's memory cleaning;
previous captures with `CLEAN=0` inadvertently still invoked launcher
pre-launch cleaning of other processes. This does not change the sampled
game's PrivateUsage, but affects physical headroom and comparison conditions.

## First integrated experiment

Quick build, saved Series X / 1440p / DLSS performance E / LOD 0.75 / FG 2x /
Reflex boost preset. Capture `ram-audit-integrated-1208-0106` (private local
profile directory) sampled 166 times, peak 23.57 GiB private; stopped after
167 s at 3.8 fps. Not a qualified performance or visual result. Heavy census,
cold translation and different settings from the historical native baseline
confound the comparison.

At roughly 120 s, address-space walk counted 6,298 MiB committed in nine
1-GiB private reservations (some sampled pages belong to mimalloc), 1,403 MiB
in upload allocations tagged to the texevents arena (up from 160 MiB in the
first walk), and 282 MiB tagged to pieces uploads (up from 32 MiB). Tags
identify allocation origin only; they do not prove current resource ownership.
Unidentified write-combined 64/32-MiB extents grew by 1,536/762 MiB; some
may be driver backing of local resources. The 8.77 GiB mapped PSO library is
not an additional private-commit charge. No subtraction from the OS total
is justified merely by releasing a COM reference.

## Second integrated experiment (light telemetry)

Capture `ram-audit-light-1208-0115`, quick SHA-256
`664681b399166297bed84deb25c79861a7585506ed85639583fa66daebd6a9de`, same
saved graphics settings, heavy census off. The 180 s gameplay window
(77-257 s since log start) completed, with 7,045 base QPC intervals,
p50 25.4 ms, p95 35.0 ms, p99 41.7 ms, median sampled 38.6 fps. No crash
or device loss; zero completed frames over 100 ms during gameplay.
This is not a native-60 preset nor a proof of full visual fidelity: the
log records dropped rendering work and a Streamline plane-size warning.

The external sampler recorded 278 rows, peak sampled PrivateUsage
23.86 GiB, OS peak commit 23.86 GiB, peak working set 20.31 GiB, minimum
available physical RAM 1.36 GiB. The last row occurs during shutdown and
must not be used as a gameplay footprint. The final audit before exit
reported 23.59 GiB private, 7.53 GiB DXGI local usage and 2.21 GiB nonlocal
usage; mimalloc committed 3.70 GiB. At 60 s, tagged XMem private commitment
was 4.46 GiB (incomplete origin coverage); its live pager recorded handed-out
pages equal to committed pages, with no resting or broken invariants.
No cross-counter sum is a reconciled total.

Final sampled mip holder census: 26,292 references removed, one live holder
of a 32-MiB buffer, one pending key and four stale keys cumulatively. The
previously mapped upload arenas' OS commitment is not proved released.
PSO census: 5,148 live owners, 4,333 digest groups and exactly 4,333 distinct
COM objects within groups, zero candidate duplicate objects. 68 exact cache
hits, 4,524 exclusions, payload cap reached. The larger number of equivalent
wrappers does not prove redundant driver objects. Do not raise the key cap
for RAM on this evidence. Idle snapshots were about 8.1 MiB, idle send
memory 48 MiB, idle scratch 21.5 MiB; allocator trim count remained zero.

Compared with the 32-minute incident, the 23.86 GiB short-run peak is not a
matched saving, and it exceeds the 16 GiB requirement by 7.86 GiB. A qualified
long-duration A/B and image comparison remain necessary before enabling the
new experimental policy or replacing the installed player.

## Verification

Quick build succeeded. Serial locked lib/bin tests of victory, victory-gpu,
victory-hle and victory-loader: 1,502 passed, 53 ignored, none failed.
Capture gameplay tests: 20 passed; Bash syntax and strict targeted Clippy
(`--all-targets -- -D warnings`) passed. Asset policy: 634 files accepted.
`git diff --check` passed. The installed player was not replaced, and no
commit, push or release was made. The captured quick binary is experimental.

## Changes and correctness boundaries

- Loader compares the prepared-image cache in bounded 64-KiB chunks and
  releases temporary original/prepared images before recursive loading.
- Pool retirement audit uses the same eligibility predicate as reclaim.
  Speculative upload growth backs off after allocation refusal, without
  restricting mandatory uploads. Relay fetch cache releases an undersized
  old allocation before replacement only after its exact fence and CPU merge.
- Mip upload retirement indexes completed sent handles by generation and
  exact fence (bounded batch), removes CPU holders outside the MIPS lock,
  and retains the existing host burial policy. The queue stores keys, not
  resource clones. `VICTORY_MIPS_UNSENT_REAP=1` is opt-in. Its independent
  census records references, distinct COM buffers and requested capacity.
- Idle snapshot pool sweeps returned Vec allocations under pressure, preserving
  active raw addresses. Cold idle command allocators can be trimmed behind
  `VICTORY_ALLOCATOR_IDLE_TRIM=1`, only with no other owner and an age gate.
- PSO interning is opt-in, compares complete canonical state and bytecode
  after digest bucketing, holds weak entries with a 32-MiB payload cap, and
  is disabled for recording. Independent bounded digest census is not an
  authority for aliasing. Shared PSOs keep their original driver label.
- Pipeline file trim is single-flight and excludes pipeline load while
  offering mapped pages to Windows. The expanded all-segment experiment is
  opt-in; it is not a private-byte reduction and is not part of the light run.

Rejected: sparse snapshot backing with late commit and allocation-failure
fallback (active recorded raw pointers could be invalidated); releasing
live title pages based on reservation-origin tags; increasing the PSO
exact-key budget without proof of distinct live duplicate driver objects;
reducing texture resolution, suppressing draw work or capping mandatory
allocations to force a number. These are not demonstrated safe savings.
