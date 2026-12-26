# Butuca's Build

*A line of the VIctory compatibility layer.*

Runs an Xbox Series X|S title's own code natively on Windows, on an **NVIDIA RTX** card, from files **you** supply. A loader
maps the title's x86-64 image, console calls (the GDK runtime, `xgameruntime`) are answered by Windows ones, console D3D12.X
(`d3d12_xs`) goes to the host's D3D12, and console RDNA2 wave64 shaders are recompiled to DXIL for wave32. Written in Rust.

> **No playable game is in this repository.** Only the approved compatibility inputs are bundled (`title.toml`, `bcpack-tables.bin`, the text files of `compat/`); a lawfully obtained copy is still required. It offers, links to
> and helps with no other, and does not endorse piracy. Not affiliated with or endorsed by any game developer, publisher,
> console or graphics card maker. Read [LEGAL.md](LEGAL.md) and [docs/asset-policy.md](docs/asset-policy.md).

## Quick start

You need: Windows 11, an **NVIDIA RTX** card with a current driver, and **your own, lawfully obtained** copy of the title.

1. Download the latest zip from [Releases](https://github.com/lennix1337/butucas-build/releases/latest) and unzip it. The program is already built: no Rust, no build.
2. Double-click [`START-HERE.cmd`](START-HERE.cmd). It checks each requirement and says in plain words what is missing, fetches
   NVIDIA's run-time files from NVIDIA (asks first, about 70 MB), asks for the folder of your copy and opens the launcher panel ([`Launcher.cmd`](Launcher.cmd)).
   Yes, it is the same panel: it is how you play from then on. The release uses DLSS through NVIDIA's Streamline files, which
   it downloads from NVIDIA (the program itself holds no NVIDIA code).
3. In the launcher, press **PLAY**. Run `START-HERE.cmd` again any time: it only does what is still missing.
   To change a folder later, open the launcher's **Folders** tab (or run `START-HERE.cmd` again). Trouble? [HELP.md](HELP.md) lists the common fixes, and the **Copy diagnostic** button there makes the text a helper needs.

To build the exe yourself instead, see [Building the exe](#building-the-exe): `START-HERE.cmd` also does that in a source checkout.

The approved compatibility inputs (`title.toml`, `bcpack-tables.bin`, the text files of `compat/`) are embedded in the executable. There is no title folder to set up.
Setup checks that your copy's executable is the build they describe, without starting the title.

## Começo rápido

Você precisa de: Windows 11, uma placa **NVIDIA RTX** com driver atual e a **sua própria cópia, obtida legalmente**, do jogo.

1. Baixe o zip mais recente em [Releases](https://github.com/lennix1337/butucas-build/releases/latest) e descompacte. O programa já vem compilado: sem Rust, sem compilar.
2. Dê dois cliques em [`COMECE-AQUI.cmd`](COMECE-AQUI.cmd). Ele confere cada requisito e diz com palavras simples o que falta,
   baixa os arquivos de execução da NVIDIA, pede a pasta da sua cópia e abre o painel do launcher ([`Launcher.cmd`](Launcher.cmd)).
   Sim, é o mesmo painel: é por ele que você joga daí em diante. A versão de lançamento usa o DLSS pelos arquivos Streamline da NVIDIA,
   que ele baixa da NVIDIA (o programa em si não tem código da NVIDIA).
3. No launcher, aperte **JOGAR**. Rode o `COMECE-AQUI.cmd` de novo quando quiser: ele só faz o que ainda falta.
   Para trocar uma pasta depois, abra a aba **Pastas** do launcher (ou rode o `COMECE-AQUI.cmd` de novo). Com problemas? O [AJUDA.md](AJUDA.md) traz os ajustes mais comuns, e o botão **Copiar diagnóstico** do launcher gera o texto que quem ajuda precisa.

Para compilar você mesmo, veja [Building the exe](#building-the-exe): num checkout do código-fonte, o `COMECE-AQUI.cmd` também faz isso.

Os dados de compatibilidade aprovados (`title.toml`, `bcpack-tables.bin` e os arquivos de texto de `compat/`) já estão incorporados no executável. Não há pasta de título a
configurar. O instalador verifica se o executável da sua cópia é a versão que eles descrevem, sem iniciar o jogo.

## Where it stands (11 December 2026)

> **Note (23 December 2026):** For the latest status, the open fronts and what is settled, start at [docs/start-here.md](docs/start-here.md); every switch tried is in [docs/tried.md](docs/tried.md). Per [docs/findings-lab-2026-12-19.md](docs/findings-lab-2026-12-19.md), `VICTORY_BURN_CARD` actually costs 1.19 ms (not 4 ms), so slopes drawn from it are void, and card-time verdicts from captures taken between native R2 memory and 19 December are void (they read zeros for culling, geometry, and constants).

**Current target: Series X fidelity, native base-present p95 at or below 16.667 ms (60 FPS), zero intervals above 50 ms in qualified gameplay, and substantial reductions in RAM and VRAM, with frame generation disabled.** Architectural changes are authorized to reach this target. This is not achieved yet. Native ray-tracing, decal relocation and water-pass compatibility still have open work; the current frame timings are not a full-fidelity certification. The exact timing and memory baseline is in [the floor measurements](docs/findings-floors-2026-12-10.md).

The profile-guided development candidates were measured on the same RTX 4070 SUPER / Ryzen 7 9800X3D / 32 GB system, with Series X, 1440p output, 720p scene upscaled by XeSS SR, LOD 1, FG off and 30-second world windows. These are base-present QPC intervals, not display scanouts or the older PresentMon test below.

The 11 December R3 transport trial removes a redundant upload bounce when the source is actually in GPU_UPLOAD memory; four real GPU readbacks passed. The combined BAR/direct trial changed p95 from 41.34 to 42.04 ms, p99 from 52.03 to 55.78 ms, and intervals above 50 ms from 17 to 26. Median working set fell by 1.52 GiB, but private commit increased by 0.16 GiB and post-window local GPU memory increased by 0.22 GiB. Both arms still excluded structure-builder work and a dispatch; neither establishes full visual fidelity. The BAR/direct options remain opt-in. The exact-adapter Vulkan aperture probe and XeSS-FG HUD-less resource-state correction passed hardware tests; see [the validation record](docs/findings-floors-2026-12-10.md). No installed binary or public release was replaced.

R4 uses a newly collected gameplay PGO profile. On the same E: runner, R3 control / R4 base / R4 XMA measured p95 47.08 / 46.86 / 43.79 ms, p99 57.3 / 60.9 / 50.8 ms, and 33 / 32 / 12 intervals above 50 ms. Median private commit was 23.53 / 22.66 / 22.69 GiB. These are experimental observations, not qualified gains: paging and draw counts differ, all windows still omit work, and GPU Busy and independent visual equivalence are unverified. The new candidate and raw/merged profiles are preserved on E:; no R4 or experimental-switch promotion. The corrected BVH trial reached gameplay but failed settling under memory and pipeline pressure. Shared ownership hooks and exact loaded-PSO provenance are implemented; the 64-PSO real-driver sample showed no private-commit saving. See the [R4 record](docs/findings-floors-2026-12-10.md).

Post-R4 source changes add an opt-in ordered BVH publication-prefix wait and an opt-in direct flag-key gather for landing. Three targeted queue tests and one landing test passed. Neither has a qualified gameplay result yet; neither is enabled by default. Native compacted-size consumption and duplicate-backing removal are still open.

The R4 ownership trial aborted before gameplay with severe memory pressure; its 81 create-only events establish no exclusive backing lifetime. The post-R4 mouse prompt adaptation passed 41 GameInput tests (one hardware-dependent test ignored). A restricted wave leader ticket experiment passed shader tests and a paired hardware replay with exact presented bytes, but did not reduce the target pass time; it is archived, not included in the next PGO source.

The 12 December [upstream review](docs/upstream-review-2026-12-12.md) inventories 485 entries from LarpCity 1.3.1 and Clancy-Larp 1.7.8, separates existing mechanisms from proposed ports, and records new local correctness work. This is development work, not a qualified frame-time gain or a new release. A separate DLSS/Series X baseline is required because the retained R4 measurements used XeSS and omitted rendering work.

The same review records six complete-gameplay DLSS/Series X comparison captures and actual-work matching. No candidate has passed the 16.667 ms p95, zero >50 ms, FG-off and complete-fidelity gate. Pipeline readiness now distinguishes persisted names from real driver load/store operations.

The new independent-switch Series X/DLSS PGO control records whole confirmed
gameplay (FG off): 38.6712ms p95, 43.0513ms p99, six intervals above 50ms,
36.18 native FPS. The settled window alone missed those six spikes.
Known dropped draws still prevent visual qualification; no probe has been
promoted to a player default.

The repeated all-off control had 33.6128ms whole-gameplay p95 but eleven
intervals above 50ms, including a 20-second freeze; the refresh-on arm did
not complete. A known compute pipeline was missing from the preload
selection. An opt-in offline compute cohort expansion now covers that
record class, but has not yet qualified in gameplay. No timing gain is
credited from these non-comparable controls.

The compute cohort PGO trial stored 1696 new exact host names in 26s,
versus six in 14s for its same-binary control. The previously stalled
compute was requested without a timeout, but the control did not request
it. Whole-gameplay p95 was 38.48/38.97ms (on/off), with 44/5 hitches
above 50ms, differing draw counts and RAM pressure. No promotion.
The revised exact SCC waterfall proof passed synthetic pixel DXIL
validation but certified zero of 512 actual refused shaders; it is
archived rather than changing the production translator.

The new DLSS warm control / candidate measured native QPC p95 37.81 / 38.64 ms, p99 41.77 / 42.34 ms and zero intervals above 50 ms in both selected 30-second windows. Both runs reported a world freeze outside the window and still omitted rendering work; no speed or memory improvement is promoted. A guarded graphics branch recovery passed synthetic tests; actual title admission is not yet established. See the same review for validation and limits.

Reanalysis from the historical camera-start marker through the settled window's end finds p95 38.47 / 39.27 ms and **5 / 9 intervals above 50 ms** for the warm control / candidate, with maxima 290.86 / 360.38 ms. Historical captures lack explicit complete-gameplay boundary evidence and cannot pass the new gate. Future live ladders record verified world entry, required end and pre-inspection boundaries, preserve the settled-window comparison and reject incomplete QPC coverage or world freeze evidence. The 60 FPS native/full-fidelity target remains open.

| Translation/journal trial | p50 | p95 | p99 |
|---|---:|---:|---:|
| A (three candidates off) | 28.1 ms | 40.7 ms | 58.9 ms |
| B (three candidates on) | 27.3 ms | 36.5 ms | 46.1 ms |
| A2 (off again) | 28.1 ms | 44.5 ms | 57.2 ms |

The first B2 attempt lost foreground focus; its retry stopped before measurement with a previously observed title watchdog signature. The improvement in B is promising, not a replicated causal p99 result. An earlier four-switch memory trial improved median time in both pairs, with inconsistent p99. The seven switches are now enabled in the shared player defaults as a cumulative trial, each independently reversible with `0`; raw-run defaults remain off. Their first run together (10 December evening, one 30-second window) measured 25.0 / 33.0 / 37.6 ms at p50 / p95 / p99, with the card busy 23.0 ms of the median frame; our CPU work with no command on the card is 22.0 ms, and the title alone holds the 16.667 ms tick. See [findings](docs/findings.md) and the [architecture and validation record](docs/architecture-overhaul-2026-12-09.md) for measurements, limits and rollback switches. The development source update is not a new public release.

Further development: exact packed vertex IA tests passed on hardware and
WARP, and two real vertex programs created host PSOs with auxiliary pixel
stages; actual title draw recovery is not yet certified. Cross-process PSO
writer exclusion passed, and opt-in fused refresh-span and writable-library
mapping candidates passed focused tests. See the [12 December review](docs/upstream-review-2026-12-12.md)
for coverage limits and remaining gates. No new gameplay speedup or default
promotion follows from these isolated tests. The subsequent v2 PGO ladder
measured integral p95 of 39.74 ms (control), 35.10 ms (four opt-ins), and
34.45 ms (grouped notes only), with 10, 9 and 7 intervals above 50 ms.
The executed-work comparison did not establish equivalent workloads, and
the native 60 FPS/full-fidelity gate remains open. An isolated PSO library
restart reused all 4428 certified host names in 3.52 s without new loads
or stores; this is a preload result, not a gameplay speedup.
The repeated v2 control reached 34.18 ms p95 and five intervals over 50 ms,
without the new switches. Historical counter publications are not a common
five-second workload window; the revised comparison uses publication-local
operation proxies, and new builds carry explicit present-QPC boundaries.
Six previously refused real graphics shaders now translate and validate
with the exact opt-in EXECZ mask-phi proof. The packed rectangle differential
also passes direct/indexed/counted indirect execution on hardware and WARP.
Neither result certifies recovered gameplay effects or all title draws.

The subsequent v4 integral controls and diagnostics identified real
submission/landing delays and an 11.77-second pipeline freeze. Targeted
preload reloaded all eight affected host PSOs from the driver in 3 seconds;
the learned-cache run had no interval above 100 ms, but its integral p95
was 39.05 ms with three intervals above 50 ms. An isolated mip-staging
trial omitted 6.02 billion bytes of redundant initialization writes;
this is not an allocation or RAM-saving measurement. The offline-qualified
shader set now contains 15 containers, including two packed vertex shaders.
Their gameplay execution and full Series X fidelity remain unqualified.
See the [updated review](docs/upstream-review-2026-12-12.md) for integral
capture metrics, coverage limits and the remaining RT/OMM blockers.

### Earlier reference measurements (4 December 2026)

| Stage | State |
|---|---|
| Boots, reaches the menu, loads a save | ✅ |
| Plays in the world (keyboard and mouse, XInput pad, DualShock 4 over USB) | ✅ |
| DLSS (Streamline) and DLSS frame generation on RTX | ✅ |
| DLSS multi frame generation on RTX 40 (built in) and RTX 30/20 (external unlocker), unofficial ([who gets what](docs/dlss.md#multi-frame-generation)) | 🟡 not yet confirmed in a play session |
| 60 fps at the median without frame generation | ✅ 60.0 fps (Series S) / 36.3 fps (Series X) |
| 60 fps at p95 without frame generation | 🟡 53.6 fps (18.66 ms, Series S) / 31.2 fps (32.01 ms, Series X) |
| Tests | `cargo test --workspace`, run by CI on every push |

**At that earlier checkpoint the goal was 60 fps at p95 (16.7 ms), without frame generation. Series S was at 60.0 fps at the median and 18.66 ms at p95; Series X (4K output) was at 36.3 fps at the median and 32.01 ms at p95.**

Ryzen 7 9800X3D, 32 GB, RTX 4070 SUPER 12 GB, Windows 11. DLSS Performance, no frame generation. PresentMon, one street scene (a save, standing still), the profile-guided build with the launcher's defaults (`pgo1203-1203-1746` for Series S, 25 s / 1,491 frames; `sx8pgo-1203-1907` for Series X, 20 s / 712 frames). Moving through the city is not measured yet.

| | Series S (1080p) | Series X (4K) |
|---|---|---|
| Frame time, median | **16.67 ms** (60.0 fps) | **27.55 ms** (36.3 fps) |
| Frame time, 95 % / 99 % / worst | 18.66 / 23.17 / 31.7 ms | 32.01 / 33.53 / 47.7 ms |
| CPU busy, median / 95 % | 16.35 / 18.13 ms | 27.24 / 31.75 ms |
| Card busy, mean (or SM util) | 14.33 ms (90.7 % SM) | 95.5 % SM (25.3 ms timed commands + 3.2 ms DLSS 4K) |

Earlier the same day on Series S, `lm0-1203-1203-1151` gave 18.02 ms median / 25.77 ms p95 (`wd2`, `wd3`, `wd4`: 17.5 to 18.3 ms median, 24.3 to 25.3 ms p95). The README of 1 December said 24.2 ms at the median and 34.9 at 95 %.

On 4 December, spinning the camera continuously for 60 s on Series S (`pgo-fresh-1204-1404`, fresh PGO, 2,877 frames, 0 crashes, 0 freezes) measures **20.3 ms median (49.3 fps)**, **34.0 ms p95**, **40.6 ms p99**, and **60.4 ms max** (down from 22.5 ms median, 39.2 ms p95, 48.6 ms p99, and 123.3 ms max on the same 60 s spin). New defaults added on 4 December:
- Direct root-SRV constant buffers (`VICTORY_ROOT_CBV=1`, budgeted per stage for 0 refused pipelines) + direct mirrored tables.
- Multi-texture enhanced barrier walking and UAV-drain elision (`VICTORY_ENHANCED_TEX_CLEAN=1`).
- Shared `GUARDS.read()` fast path in `watch::kernel_writing` (`VICTORY_KERNEL_WRITE_SHARED=1`, cutting guard lock wait -45% and streaming request time -42%) and reduced `dstorage` wakeups.
- Per-pass render-target/depth state cache (`VICTORY_TARGETS_READY_CACHE=1`) and vertex/index input resolution cache (`VICTORY_INPUT_READY_CACHE=1`).
- Faster BCPack texture decompression (+5–12% throughput in `victory-formats`).

### Where the time goes

Two runs with a part of the work switched off (PresentMon, 2 December; the levels are of that day's build, so read the
differences, not the levels):

| | 95 % |
|---|---|
| With no work on the card (`nullgpu-1202-0159`) | 21.79 ms |
| With none of the title's draws made (`nulldraws-1202-0209`) | 18.78 ms |

- The card is busy about 16.8 ms of each frame. That alone is close to the 16.7 ms goal, with nothing to spare.
- The frame is the cycle of our thread that submits the title's lists. It does about 13 ms of work a frame.
- Even with the card doing nothing, or with no draws at all, the 95 % stays over 16.7 ms. So the card is not the only wall:
  the title's own CPU frame and the rest of the layer hold it too. Reaching 60 at p95 needs the CPU side cut first.

### The picture

Meshes, hair and plants used to go missing for a frame. The cause was found on 1 December: lists were translated while the title
still wrote their descriptors. The launcher now looks at them again at the submission (`VICTORY_THIN_VERIFY`), and in the
runs after it none was missing (0 of 4,546 frames). A second flicker, tied to the early fences, is open and those are off by
default. Details: [docs/findings.md](docs/findings.md) and [docs/visual-fault.md](docs/visual-fault.md).

Series X at 3440x1440 is slow (some 21 fps in a run of 1 December). The title's ray tracing is off; an estimate of indirect
light stands in. Some 150 draws a frame are left out (passes known to be slow or wrong here).

## Playing

`START-HERE.cmd` does all of this for you (see Quick start). By hand:

1. Have **your own, lawfully obtained** copy in a folder outside this one, and name it in `VICTORY_GAME_DIR`, or in a `local.cmd`
   beside the launcher: `if not defined VICTORY_GAME_DIR set "VICTORY_GAME_DIR=<folder>"`. `local.cmd` is not in Git.
2. Build (below).
3. Start [`Launcher.cmd`](Launcher.cmd): a panel with tabs for picture, performance, controls, experimental and diagnostics (presets, a dot on each default,
   the last choices kept), which starts `Play-VIctory.cmd` with what you picked (amber notes mark what is not proven). The **Engine** choice on the first tab can also install and launch [Larp](https://github.com/gamingwithhomie/larp) (`scripts/larp.ps1`, see [HELP.md](HELP.md) / [AJUDA.md](AJUDA.md)) without touching VIctory's settings; because `Launcher.cmd` now runs the native Rust launcher (which does not yet expose Larp), use [`Launcher-Legacy.cmd`](Launcher-Legacy.cmd) for Larp until parity lands. Or start
   [`Play-VIctory.cmd`](Play-VIctory.cmd) itself. It sets every default, preloads shaders only if the translator, its settings,
   the driver or the exe's path changed, and runs `target\release\victory.exe`.

The approved inputs (`title.toml`, `bcpack-tables.bin`, `compat/`) are embedded and are the one source at run time. `VICTORY_TITLE_DIR` is a developer's override of them ([docs/architecture.md](docs/architecture.md)); the launchers do not pass it on. Other private experimental facts are not distributed; paths requiring them retain their guarded fallback when evidence is missing.

**F1** settings, **F3** stats. `VICTORY_CACHE_DIR` and `VICTORY_DATA_DIR` say where caches and saves go.

## Building the exe

Only for building from source (a checkout of this repository; `START-HERE.cmd` does these steps for you). Windows 11 x64, [Rust](https://rustup.rs) (the toolchain is pinned), Visual Studio Build Tools with "Desktop development with C++".

```powershell
git clone https://github.com/lennix1337/butucas-build
cd butucas-build
.\Get-NVIDIA-DLSS.cmd                                   # NVIDIA's Streamline run-time files, once
cargo build --release --locked -p victory               # target\release\victory.exe
cargo build --release --locked --manifest-path launcher-native/Cargo.toml --target-dir launcher-native/target
Copy-Item launcher-native\target\release\victory-launcher.exe target\release\  # for Launcher.cmd locally
```

**Replacement programs.** Some of the title's shader programs can be replaced by hand-written ones (ray tracing walks, a water program). They are derived from the title, so they are not in the tree. A build whose `VICTORY_REPLACE_PACK_DIR` names the folder of the compiled ones (the absolute path of `shaders-replace\out`) packs them into the executable; `scripts/pgo.sh` and `START-HERE.cmd` set it when the folder is beside the data folder. Without it, the released package included, the build warns and the run's log says so: host ray tracing (`VICTORY_RT_HOST`) then comes from the player's own files, translated by the preload before the first start (`VICTORY_RT_AUTO`, on by default, [how](docs/rt-host-plan.md)), and the water program is not replaced. **An executable built with replacement programs is for your own machine: do not distribute it** ([docs/asset-policy.md](docs/asset-policy.md)).

Release builds do not fetch or link `third_party\dlss` (as `.github/workflows/release.yml` builds): DLSS runs through NVIDIA's Streamline files fetched by `Get-NVIDIA-DLSS.cmd` (or `START-HERE.cmd`) and loaded at run time (`VICTORY_DLSS=1`). Running `bash scripts/dlss/fetch.sh` (needs Git's bash) is optional and only needed for local builds that link the NGX DLSS SDK directly (`VICTORY_DLSS=ngx`).

| Build | Command | For |
|---|---|---|
| Release | `cargo build --release --locked -p victory` | playing |
| Player's (profile-guided) | `bash scripts/pgo.sh train`, play a while, then `bash scripts/pgo.sh use`; copy `victory.exe` and `victory.pdb` from `$PGO/use/release` to `target\release` | playing, the fastest; what is measured above |
| Quick | `cargo build --locked --profile quick -p victory --features ab` | trying a change, live switches with `VICTORY_AB` |
| Diagnostics | `cargo build --locked --profile diag -p victory --features diagnostics` | timelines and captures: `Play-VIctory.cmd diag` |

## Documents

| | |
|---|---|
| [docs/render/](docs/render/README.md) | **how a frame is rendered**, thread by thread and byte by byte, in ten parts |
| [AGENTS.md](AGENTS.md) | the rules for working in this tree, for people and coding agents |
| [docs/tried.md](docs/tried.md) | every switch and idea with its verdict: read before proposing a change |
| [docs/findings.md](docs/findings.md) | the measurements, run by run |
| [docs/measuring.md](docs/measuring.md), [docs/replay.md](docs/replay.md) | measuring a run, replaying a frame |
| [docs/visual-fault.md](docs/visual-fault.md), [docs/errors.md](docs/errors.md) | a wrong picture, a warning |
| [docs/architecture.md](docs/architecture.md), [docs/field-notes.md](docs/field-notes.md) | the crates, threads and dead ends |

## Where it comes from

A line of its own over [VIctory](https://github.com/Marvisak/VIctory), [foxhound](https://github.com/readmet3xt-lab/foxhound),
[VIctory-NVIDIA](https://github.com/trustno1-coder/VIctory-NVIDIA), [VIctory-NVIDIA-RT](https://github.com/Kemerd/VIctory-NVIDIA-RT),
[cool_fox](https://github.com/codec-d/cool_fox) and others; their READMEs and credits are kept in
[docs/README-upstream.md](docs/README-upstream.md) and [NOTICE.md](NOTICE.md).

GPL-3.0-or-later, see [LICENSE](LICENSE).
