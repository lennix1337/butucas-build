# Errors and the ledger

Every WARN/ERROR kind the layer logs is kept in a ledger outside the repo
(asset policy: logs hold game data). Read it before you chase a fault, and
check against an independent reference before you change a console format or layout.

- **Ledger.** `python -I <data dir>\tools\erros\erros.py [run folder]`
  writes `<data dir>\issues\erros\ERROS.md` (and `.html`) for people
  and `erros.json` beside it for agents: per kind the stable id (the
  `id="E-..."` field of the log line, or the id of its code site), count per
  run, trend, code site, reference, status, branch or switch and next
  step; shader failures by cause. Given a run folder
  it also writes `<run>/errors.json`. `capture.sh` calls it at the end of
  every run (`VICTORY_ERROS_TOOL` points at another copy; a missing tool is
  skipped) and adds an "Erros" section to `report.md`: top open kinds and
  kinds new against the previous run. Ids come from
  `<data dir>\tools\erros\errids.py` and `crates/victory-core/src/errid.rs`.
- **Status.** `<data dir>\issues\erros\status.json` is kept by hand:
  exact kinds win over `rules` (regex, first match), each with `status`
  (`open`, `investigating`, `fixed-in-branch`, `fixed-in-main`, `benign`),
  `branch`, `switch`, `reference` (free text) and `note`. A branch that reaches `integ-main`
  turns `fixed-in-branch` into `fixed-in-main` by itself. When you fix or
  dismiss a kind, edit its entry in the same task; the ledger's self-check
  lists kinds with no entry and rules that match nothing.
- **Rule.** A fix of a console format or layout (texture tiling, element
  size, sampler or descriptor word, swizzle) comes with a reference check:
  the failing check before and the same check passing after, in the commit
  message. A correction of a decode that an independent reference confirms
  may go in directly; a guess that nothing confirms goes behind a
  `VICTORY_*` switch, off by default.
- **The flight recorder** (`docs/render/10-tools-and-debugging.md`, section 5.5) logs at INFO, target
  `victory_gpu::flight`, so a failure to write a dump has no WARN id: read the `flight recorder: ... not
  written` line, and the `flight: ...` lines for the card and the counters. Two warnings are its own:
  `E-GPU-FLIGHT-NO-DISPATCH` (Windows refused thread profiling: long spans will not say why they waited) and
  `E-GPU-FLIGHT-NO-SAMPLER` (no stacks of stalls).
- **Replaying a visual fault.** Speckle, a wrong colour on skin or a flicker
  is not in the ledger: use `scripts/capture/visual-bug.sh` (see the section
  above and `docs/replay.md`) to record the frame and name the pass, then
  check that pass's views against a reference.
