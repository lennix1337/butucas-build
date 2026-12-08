# 7/12: audio deadlines and native frame tail, LARP follow-up

The last controlled native run (`larp-compact-native99-1207-1207-1851`)
had 2,272 base intervals, p50/p95/p99/p99.9 25.6/36.3/46.0/55.3 ms,
97.7% over 16.667 ms, minimum available physical RAM 428 MiB and mean
SM utilization 94.2% (not frame-specific). The subsequent manual log reached
33.2 GiB process commit and reported a 350 ms freeze during streaming.
The audio symptoms are reported by the operator; these logs contain no
timestamped audio underruns, so the relationship to paging is unproven.

- LARP #515 plus its shared-context synchronization correction: the mixer
  can advance its XMA read cursor under a short ring lock independently of
  the voice decoder (`VICTORY_XMA_SPLIT=1`, opt-in). The decoder serves
  productive voices in rounds and merges only its own context bits.
- #654: `VICTORY_SOUND_THREADS=1` registers known audio threads in MMCSS
  Pro Audio, without guessing from sleep patterns or raising unrelated
  threads to time-critical priority. The registration is thread-owned.
- #1585: reuse compressed-frame and PCM scratch in XMA and retain initialized
  fread scratch within its existing chunk limit. Opus already has reusable
  scratch; its opt-in asynchronous queue now publishes counters only after
  a successful ordered send. The DSP already has its split FFT and gain ramp.
- #3183: `VICTORY_HOST_RAM_FLOOR_MB=auto` uses one eighth of installed physical
  RAM, clamped to 768–4096 MiB, in the existing optional card-copy admission.
  The host-copy fallback is unchanged; this is not a commit cap, and the
  effect on residency or frame time must be measured.
- #3170: the placement hook uses sixteen stack entries before allocating,
  with the same ordered nonempty ranges and heap fallback.

The overlap carry from #722 was removed during review until the
title's actual overlap allocation and terminal versus chained stream contract
are established. The full #3045 deferred texture port would publish textures
before the upload and COPY_SOURCE transition; the existing submission-based
readiness must remain. #860 locks up to 1 GiB of audio memory; this is not
appropriate with only 428 MiB available in the measured run. #2458 parallel
XMA decode requires an independent buffer ownership proof. #3145 changes
thousands of shader optimizer lines, overlaps local passes, and the local
wide-load experiment was already flat/worse on replay. No such changes are
activated by this round. No native or displayed frame-time gain, audio fix
in gameplay, or full visual-fidelity validation is claimed.

Validation: the first locked workspace suite passed; after independent
review removed the carry and restored the live context path with split off,
the formats and HLE suites passed again (259 HLE tests passed, 3 ignored).
Both strict workspace Clippy modes passed, as did git diff --check. No player
executable was rebuilt or installed during that review.

The owner subsequently requested activation of all three switches in the
launcher defaults. Their runtime benefit remains unmeasured.
