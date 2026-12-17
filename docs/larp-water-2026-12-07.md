# Water and reflection correctness candidates

The upstream PRs were checked against the existing translator and its pipeline
policy. No gameplay or frame-time measurement was made in this round.

- #3251: `VICTORY_RCP_QUANTIZED=1` selects regular f32 reciprocals that feed
  quantization through data moves, selects, phis and at most one floating
  arithmetic instruction. The correction uses integer mantissa arithmetic;
  exceptional inputs, non-normal host results and integer-divide estimates
  retain the previous lowering. Two extracted Rust math regressions passed,
  including 20,000 random inputs and the even-width binning case; an
  independent bit model found no mismatches in 184,434 eligible cases. The
  integrated IR and DXIL tests are written but not run.
- #1090: `VICTORY_WATER_TILE_ALLOC=1` independently selects the external
  `shader.water_tile_alloc` rules. Two native allocation sequences were
  adapted to reserve one slot per active lane, preserving classification,
  bindings and stores. The existing executable translated the isolated
  rules through its legacy patch reader (one compute program, all 11
  resources tracked, no missing resource); the new selector itself is not
  compiled or tested on the card. The HLSL replacement is not used.
- #2404, #637 and #408: the combined external candidate adds four verified
  container identities to the existing idle-LDS guard list, covering water
  culling, one transmission mip and two volumetric programs. Another mip
  contains no LDS read; one submerged variant was not located in the scoped
  external corpus. #408 also has an opt-in mixed LDS plain/atomic region
  conflict check (`VICTORY_LDS_MIXED_GUARD=1`). It can require a different
  lowering or expose an unsupported program, so remains off pending corpus
  validation. The actual emitted guard for the new selections is untested.
- #637/#24: `VICTORY_WATER_INIT=1` selects six initialization sites in four
  verified containers. The lowering checks the literal LDS stores, saved
  EXEC, thread-zero expression, group dimensions and converged execution.
  It elects one active guest lane across both host waves and orders its
  two stores before subsequent accesses. Missing sites or unsupported
  lowering forms are rejected. This repairs the intended initialization
  when thread zero is inactive; it does not preserve undefined LDS reads.
  The legacy all-lane patch is incompatible with this candidate.
  `VICTORY_MASK_RESTRICT=1` restricts selected VALU masks under proven block
  reachability using exact low/high pairs and bounded BDD work. An independent
  model checked 65,536 function/care pairs and 262,144 cared assignments with
  no discrepancy. `VICTORY_EMPTY_EXEC_SKIP=1` retains an EXECZ skip when a
  bounded deterministic analysis proves an empty-mask cycle.
- #2978: `VICTORY_EXEC_LOAD_SKIPS=1` implements a narrowly certified host-wave
  vote without removing the original guest CFG or per-lane guards. It admits
  only fixed CBV reads with no scalar live-out and lane-local arithmetic;
  it requires identical resource trace, PSV0, host metadata and wave size,
  with no barriers in either form. Failed certification retains the original
  translation. The actual terrain container has not been mapped, so the
  external selection is empty and no real terrain shader is enabled.
- `VICTORY_WATER_RESTORE=1` admits only the four explicitly selected water
  pipelines that also have the initialization and idle-LDS corrections
  selected; explicit exclusions take precedence. It does not enable other
  heavy programs. This is a candidate gate, not proof of successful emission.
  The existing replacement path is not used. The NIS header change in #408
  has no local implementation target; #714's generic rewrite is unnecessary
  for the isolated #1090 candidate.

All new switches are off by default. Cache keys include their relevant
state and external rules. No heavy water passes were enabled, no global shader
replacement was enabled, and no installed player binary or facts were changed.
The combined external facts candidate adds four idle-read identities, two
native patch rules, six initialization sites and four restoration identities.
Synthetic Rust tests cover the new lowering certificates and negative cases,
but have not been run. The title process was active during this round and
available memory was below the build threshold, so workspace tests,
Clippy, policy, new build, DXIL/PSO corpus validation and live visual checks
remain outstanding. No FPS gain or water fix in the installed executable is
claimed.
