# Pipeline prep-workers go/no-go and `EARLY_SIGNAL` hazard spike

Design/spike deliverable for Plan 028. Grounded strictly in live source code,
prior doc records, and the RTX 4070 SUPER / Ryzen 9800X3D measurements recorded
in [findings-lab-2026-12-19.md](findings-lab-2026-12-19.md). No runtime code was
changed and no game capture was run.

---

## Executive summary

| Part | Subject | Verdict | Core reason |
|---|---|---|---|
| **Part A** | `VICTORY_PREP_WORKERS` / `VICTORY_PREP_MODEL` (`host/prep.rs`, 928 lines) | **GATE/DEFER** (with a small follow-up to remove or `cfg`-gate hot hooks from `submit_cut`) | On the current RTX 4070 SUPER RT workload the card is the wall (`1.19 ms` card = `+1.13 ms` p50, vs `~2 ms` submit = `+0.04 ms` p50). Even eliminating 100% of overlapping `victory-submit` prep predicts **< 0.3 ms p50**, below the A/B noise floor, and no dispatcher exists yet. |
| **Part B** | `VICTORY_EARLY_SIGNAL` (`host/early_signals.rs`) | **RETIRE** (keep `VICTORY_EARLY_CLEAN_SIGNAL` ON as the safe replacement) | Unbounded/send-time signaling violates Rule #2 (write-after-signal races over memory with pending landings), `VICTORY_EARLY_SIGNAL=0` is already pinned in `apps/victory/play-defaults.txt:345`, `w61-early` levels 3–4 still lost geometry in 25 s, and `VICTORY_EARLY_CLEAN_SIGNAL` (`host/early_clean.rs`) already delivers the exact safe subset for `Flight::owes_nothing()`. |

---

## Part A — `VICTORY_PREP_WORKERS` go/no-go

### 1. Code inventory of `prep.rs` hook sites

All references found via `rg "prep::|VICTORY_PREP_" crates/victory-gpu/src/`:

| Site | Symbol / role | Notes |
|---|---|---|
| `crates/victory-gpu/src/host/prep.rs:1-928` | `workers()`, `model_on()`, `Tickets` (T-A..T-D), `GroupTickets`, `Ticket`, `Timer`, `line()`, `dispatch()` | Module header (`prep.rs:34-40`) states no dispatcher exists for parallel group prep. |
| `crates/victory-gpu/src/host/submit.rs:131,176` | `prep::commit(after.elapsed())` | Called after `send_late` / `execute_own` release `submitted`. |
| `crates/victory-gpu/src/host/submit.rs:253-254` (now inside `admit_submission`) | `prep::Timer::begin(runs)`, `prep::group()` | Called under `HOLD_SUBMIT` on every late submission. |
| `crates/victory-gpu/src/host/submit.rs:318,478,535-536,576,586,617,622,721,755,759` (pre-026 lines) | `prep::enter` (T-A `Plan`, T-C `Stale`, T-B `Declare`, T-D `Send`) and `prep::cut` (`SEC_HEAD`, `SEC_ASK`, `SEC_STALE`, `SEC_REFRESH`, `SEC_STEPS`, `SEC_DECLARE`) | Always checked on the serial `victory-submit` path even though `workers() == 1` by default. |
| `crates/victory-gpu/src/host/meter_window.rs:196` | `prep::line(frames)` | Logs `"prep model"` and `"model:"` lines when enabled. |
| `crates/victory-gpu/src/queue/behind.rs:1314-1325,1616-1618` | `crate::host::prep::dispatch(...)`, `STOP_VALUE`/`STOP_FENCE`/`STOP_OTHER` | Admission classification hook in the queue line. |
| `crates/victory-gpu/src/shadow/relay_prep.rs:47,95,485` | `shadow::Prep` | Per-group preparing number and snapshots (currently entered only when `workers() > 1`). |
| `crates/victory-gpu/src/watch/journal.rs:68`, `watch/standing.rs:24` | `ask_once_standing` | Per-group standing write-watch askings (unused when `workers() == 1`). |
| `crates/victory-gpu/src/host/stale_beside.rs:13` | `stale_beside::possible(..., tickets.is_none())` | Disables `STALE_BESIDE` whenever `tickets` is `Some`. |

Note: `VICTORY_PREP_FRONT_PLAN` (`crates/victory-gpu/src/host/summary/front_plan.rs:18`) is a separate feature unrelated to `prep.rs`.

### 2. Existing measurements

- `docs/archived-branches.md:92` and `docs/findings.md:139-144`: *"nothing measured; dispatcher never written"*.
- `docs/render/README.md:65` and `docs/render/05-submission.md:537`: `VICTORY_PREP_WORKERS` above 1 prepares nothing in parallel; it only walks through the ordered `Tickets` gates serially.
- Current RTX 4070 SUPER / Ryzen 9800X3D baseline (`docs/findings-lab-2026-12-19.md`, 17 in-run A/B pairs of 2.2 s, RT on, camera turning, 1440p DLSS Performance, FG off):

| Added work | Measured p50 delta | Measured p95 delta | Implied slope (p50) |
|---|---:|---:|---:|
| `+1.19 ms` on card (`VICTORY_BURN_CARD`) | `+1.13 [+0.59, +1.56] ms` | `+2.11 [+0.27, +4.14] ms` | **~0.95 ms / ms** |
| `+~2.0 ms` on `victory-submit` (`VICTORY_BURN_SUBMIT`) | `+0.04 [-0.31, +0.38] ms` | `+0.67 [-2.25, +3.26] ms` | **~0.02 ms / ms** |
| `+70 ms` summed across list threads | `+0.94 [+0.40, +1.48] ms` | `+6.45 [+3.06, +8.61] ms` | **~0.013 ms / ms** |

### 3. Quantitative prediction model ("Predict before building")

- Earlier diagnostics (`docs/findings.md:559-590`, `p10` / `esd`, older CPU-bound base) showed the only two sections `prep.rs` allows to overlap across groups are `asking` (~3.0–3.4 ms) and `refresh_front` (~3.3–6.1 ms) — **6.3–9.5 ms** of summed submit-thread time at most, before accounting for non-admitted groups (`Why::Wait`, `Why::Steps`, `Why::Reads`, `Why::Queue`).
- Even under an optimistic upper bound where **100%** of `asking + refresh_front` overlaps (`9.5 ms` saved on `victory-submit`):
  - **On today's GPU-bound RTX 4070 SUPER RT frame** (slope `0.02 ms` p50 per ms of `victory-submit`, 95% CI `[-0.16, +0.19]`):
    - Predicted p50 gain = `9.5 ms * 0.02 = 0.19 ms` (point estimate, overlapping zero and below the `~0.3 ms` A/B noise threshold).
    - And `VICTORY_PREP_WORKERS` adds cross-thread spin/park hand-overs across 4 ticket chains (`SPIN = 4000`, `prep.rs:109`) plus extra `Shadow::update_around` conflict checks and card-step coordination (`docs/findings.md:163-169`).
  - **If the card wall is later reduced below ~17 ms** (turning the frame back into a `victory-submit`-bound frame like `es4`'s `0.6 ms` p50 per ms slope):
    - Overlapping even 40% of `asking + refresh_front` (`~3 ms`) could predict `~1.8 ms` p50 gain, which would justify revisiting a dispatcher.

### 4. Verdict for Part A: **GATE/DEFER**

- **Do NOT implement the `VICTORY_PREP_WORKERS` dispatcher today.** The predicted p50 win on the current RTX 4070 SUPER RT workload (`~0.19 ms` optimistic ceiling) is below the `~0.3 ms` noise threshold because the card is the wall.
- **Do NOT delete `shadow::Prep` or `watch::ask_once_standing` yet** — they are small, isolated, and cleanly reusable if card time drops below ~17 ms and `victory-submit` becomes the wall again.
- **Follow-up (optional, S):** Gate `prep::Timer`, `prep::group`, `prep::enter`, `prep::cut`, and `prep::commit` in `submit.rs` and `prep::line` in `meter_window.rs` behind `#[cfg(feature = "diagnostics")]` (or remove the hot-path `submit_cut` hook checks when `diagnostics` is off).
- **Re-open trigger:** Re-run `VICTORY_PREP_MODEL=1` in one owner-approved `quick-diag` capture **only after** card-time optimizations bring GPU busy time close to or below `victory-submit` time (or if a future `VICTORY_BURN_SUBMIT` slope exceeds `0.25 ms` p50 per ms of submit).

---

## Part B — `EARLY_SIGNAL` hazard analysis

### 1. Code trace: where a title fence is signaled before `relay_land` completes

Three distinct paths exist:

1. **`VICTORY_EARLY_SIGNAL=1` or `2` (`crates/victory-gpu/src/host/early_signals.rs:82-120,127-130,150-152`)**
   - `early_signals()` (`early_signals.rs:82-84`) is `false` by default and explicitly pinned to `0` in `apps/victory/play-defaults.txt:345`.
   - When `early_signals()` is `true`, `late_signal(fence, value)` (`early_signals.rs:127-130`) returns `false` immediately, bypassing `line.enqueue_signal(fence, value)`. The caller (`queue.rs::signal` / `queue/behind.rs::signal`) therefore calls `fence::set` **at the send**, before the flight has run on the card or landed in `Host::relay_land` (`host/relay.rs:869-1019`).
   - When `VICTORY_EARLY_SIGNAL >= 2`, `early_writes()` (`early_signals.rs:108-111`) makes `tell_writes` (`early_signals.rs:113-121`) store bottom-of-pipe `Late::Write` values straight into title memory at submission time before the flight executes or lands.
   - `early_bound()` (`early_signals.rs:88-106`) only bounds the card to lag by at most one present (`host.fence.GetCompletedValue() < before`). It does **not** track which memory ranges a prior flight still owes title memory.
   - `late_fence_pending` (`early_signals.rs:150-152`) also returns `false` when `early_signals()` is enabled.
   - `settle.rs:48` and `subpage.rs:55,61` explicitly disable optimizations when `early_signals()` is active.

2. **`Host::relay_land` (`crates/victory-gpu/src/host/relay.rs:869-1019`)**
   - Without `early_clean`, `relay_land` completes all card-copy fetches/merges (`relay_card_back`, `relay.rs:914-920`), all PC-copy merges (`hand_back.merge()`, `relay.rs:922`), `copy_back_done` (`relay.rs:927-931`), and `read_backs` (`relay.rs:956-960`) **strictly before** writing `Late::Write` (`relay.rs:978-984`) or signaling `Late::Signal` (`relay.rs:985-990`).
   - Because `relay_worker` only lands flights after `host.fence` reaches their target, every owed range is complete in title memory before Rule #2 releases it back to the title.

3. **`VICTORY_EARLY_CLEAN_SIGNAL` (`crates/victory-gpu/src/host/early_clean.rs:1-101`, ON by default)**
   - Called at the top of `Host::relay_land` (`relay.rs:878`).
   - `early_clean::tell` walks `items` in line order and stops (`break`) at the **first** `Late::Run(flight)` where `!flight.owes_nothing()` (`early_clean.rs:73-78`).
   - `Flight::owes_nothing()` (`early_clean.rs:36-53`) returns `false` conservatively if the flight has any `readback_ranges`, `card_late`, non-empty `back` shader-write ranges, non-`picked` `card.ranges`, `own.writes_copies()`, `backs`, `texture_backs`, `rt_posts`, or `photo` (or `indirect_trace`/`decal_capture` under `diagnostics`).
   - Therefore, signals and bottom-of-pipe writes **before** the first owing flight are delivered early without waiting for merges (recovering the 4–13 ms merge tail for clean prefixes) while strictly upholding Rule #2.

### 2. Memory ranges that race under `VICTORY_EARLY_SIGNAL`

Whenever a flight is owed *any* of the following, signaling its title fence at send time lets the title immediately reuse the underlying ring/buffer memory before `relay_land` executes:

- **Shader-written card-copy ranges** (`flight.card.ranges` with `!r.picked`, landed via `relay_card_back` -> `land::piece` / `shadow.land_card*` at `relay.rs:780-830`).
- **Shader-written PC-copy ranges** (`flight.back` where `!shadow.carded()`, landed via `RelayBack::merge` -> `shadow.land_back` at `relay.rs:281-320`).
- **Texture and buffer read-back ranges** (`flight.readback_ranges`, `deferred.backs`, `deferred.texture_backs`, landed at `relay.rs:956-960`).
- **Title-buffer copies performed by `own` card steps** (`own.writes_copies()`).

As recorded in `docs/render/01-frame-and-threads.md:290` and `docs/render/03-descriptors-and-constants.md:300`, when the title reuses its per-frame ring for a new frame (e.g., culling counters), the delayed landing writes the earlier flight's bytes over the new frame's ring state, causing foliage/hair/ground marks to vanish. `VICTORY_LAND_NEWER=1` (`crates/victory-gpu/src/land.rs:1077-1110`) tries to skip dwords that differ from both `had` and `card`, which is only a heuristic — it cannot distinguish a title overwrite to the same value or a byte-level ABA race, and `docs/archived-branches.md:57` records that even bounded landing variants (`w61-early` levels 3 and 4) still produced 3 and 1 real vanishings in 25 s (with level 4 costing `+13 ms` p50).

### 3. Doc consistency check

- `docs/render/README.md:56` lists *"Landing over memory the title was told it may use again (06, `EARLY_SIGNAL`)"* as an open fault.
- `docs/render/06-landing.md:399` and `docs/render/05-submission.md:520` accurately state `VICTORY_EARLY_SIGNAL=0` is off.
- However, `docs/render/README.md:56` omits that `VICTORY_EARLY_CLEAN_SIGNAL` (`host/early_clean.rs`, ON by default) already resolves the safe subset for non-owing flights. No contradiction blocks this spike; a future doc reconciliation pass can cross-reference `early_clean.rs` in `docs/render/README.md`.

### 4. Verdict for Part B: **RETIRE**

- **Do NOT re-enable `VICTORY_EARLY_SIGNAL`.** It breaks Rule #2 unconditionally, produces verified visual vanishings, and its historical `-1.35 ms` p50 / `-5.96 ms` p95 win came from the Dec 2026 CPU-bound pre-RT workload (`es2`, `p0ab3`) where the title and `victory-submit` alternated on fence waits.
- **Keep `VICTORY_EARLY_CLEAN_SIGNAL` ON** (`host/early_clean.rs`) as the exact, race-free replacement for clean prefix flights.
- **Follow-up (optional, S):** Remove the dead `VICTORY_EARLY_SIGNAL` branch from `host/early_signals.rs` (keeping `late_signal`, `late_fence_pending`, `late_met*`, `tell_writes` non-early path, and `signal_age`), and update `docs/render/README.md:56` to mark `EARLY_SIGNAL` retired in favor of `VICTORY_EARLY_CLEAN_SIGNAL`. Keep `VICTORY_LAND_NEWER` off/gated (or retire alongside it after confirming no other caller uses it).

---

## Open questions & maintainer decision gate

1. **Part A (`prep.rs`):** Confirm whether to leave `prep.rs` gated as-is until GPU time falls below ~17 ms, or schedule a small follow-up plan to `#[cfg(feature = "diagnostics")]`-gate the `prep::*` calls in `submit.rs` and `meter_window.rs`. (Recommended: leave `shadow::Prep` and `watch::ask_once_standing` intact; optionally gate `prep::*` behind `diagnostics`.)
2. **Part B (`EARLY_SIGNAL`):** Confirm formal retirement of `VICTORY_EARLY_SIGNAL` (and update `docs/render/README.md:56` to point at `VICTORY_EARLY_CLEAN_SIGNAL`). (Recommended: retire `VICTORY_EARLY_SIGNAL`; never ship a heuristic Rule #2 bypass.)
