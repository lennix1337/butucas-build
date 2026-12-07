# Butuca's Build

*A line of the VIctory compatibility layer.*

Runs an Xbox Series X|S title's own code natively on Windows, on an **NVIDIA RTX** card, from files **you** supply. A loader
maps the title's x86-64 image, console calls (the GDK runtime, `xgameruntime`) are answered by Windows ones, console D3D12.X
(`d3d12_xs`) goes to the host's D3D12, and console RDNA2 wave64 shaders are recompiled to DXIL for wave32. Written in Rust.

> **No playable game is in this repository.** Only the two approved compatibility inputs are bundled; a lawfully obtained copy is still required. It offers, links to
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

The approved compatibility inputs (`title.toml`, `bcpack-tables.bin`) are embedded in the executable. No separate title folder is needed.
An optional local folder with a complete pair overrides both together; otherwise the bundled pair is used. Setup checks TOML syntax,
BCPack table structure and the executable build identifier when supplied, without starting the title.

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

Os dados de compatibilidade aprovados (`title.toml`, `bcpack-tables.bin`) já estão incorporados no executável. Não é necessário configurar
uma pasta de título separada. Uma pasta local opcional com os dois arquivos substitui o par incorporado; sem ela, vale o padrão.
O instalador verifica a sintaxe TOML, a estrutura das tabelas BCPack e a identidade da versão do executável, quando informada, sem iniciar o jogo.

## Where it stands (4 December 2026)

| Stage | State |
|---|---|
| Boots, reaches the menu, loads a save | ✅ |
| Plays in the world (keyboard and mouse, XInput pad, DualShock 4 over USB) | ✅ |
| DLSS (Streamline) and DLSS frame generation on RTX | ✅ |
| 60 fps at the median without frame generation | ✅ 60.0 fps (Series S) / 36.3 fps (Series X) |
| 60 fps at p95 without frame generation | 🟡 53.6 fps (18.66 ms, Series S) / 31.2 fps (32.01 ms, Series X) |
| Tests | `cargo test --workspace`, run by CI on every push |

**The goal is 60 fps at p95 (16.7 ms), without frame generation, with nothing missing from the picture. Series S is at 60.0 fps at the median and 18.66 ms at p95; Series X (4K output) is at 36.3 fps at the median and 32.01 ms at p95.**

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
   the last choices kept), which starts `Play-VIctory.cmd` with what you picked (amber notes mark what is not proven). The **Engine** choice on the first tab can also install and launch [Larp](https://github.com/gamingwithhomie/larp) (`scripts/larp.ps1`, see [HELP.md](HELP.md) / [AJUDA.md](AJUDA.md)) without touching VIctory's settings. Or start
   [`Play-VIctory.cmd`](Play-VIctory.cmd) itself. It sets every default, preloads shaders only if the translator, its settings,
   the driver or the exe's path changed, and runs `target\release\victory.exe`.

What is known of your copy of the title (places in its image, programs that need care, a format's tables) is not in this
repository. It is read from a folder of yours, `VICTORY_TITLE_DIR` ([docs/architecture.md](docs/architecture.md)); without it the title
does not get into the world (its compressed textures cannot be read), and the launcher stops and says so. The folder is made from
your own copy and is not handed out.

**F1** settings, **F3** stats. `VICTORY_CACHE_DIR` and `VICTORY_DATA_DIR` say where caches and saves go.

## Building the exe

Only for building from source (a checkout of this repository; `START-HERE.cmd` does these steps for you). Windows 11 x64, [Rust](https://rustup.rs) (the toolchain is pinned), Visual Studio Build Tools with "Desktop development with C++".

```powershell
git clone https://github.com/lennix1337/butucas-build
cd butucas-build
bash scripts/dlss/fetch.sh                              # NVIDIA's DLSS SDK into third_party\dlss (needs Git's bash)
.\Get-NVIDIA-DLSS.cmd                                   # NVIDIA's run-time files, once
cargo build --release --locked -p victory               # target\release\victory.exe
```

Without the DLSS SDK the build works, but the title falls back to its own upscaler and dies some 50 s in.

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
