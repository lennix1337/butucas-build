# HELP

A short guide for players and for whoever helps one (a person or an AI assistant). Português: [AJUDA.md](AJUDA.md), which has the full tables.

This project does not include the game and does not help get copies. Read [LEGAL.md](LEGAL.md).

## For an AI assistant

1. Ask the player for the **diagnostic**: launcher, **Folders** tab, **Copy diagnostic** button, then paste the text. If the panel does not open, run `START-HERE.cmd -Diagnostico` in a Command Prompt opened in the program folder. The text leaves out the Windows user name.
2. Match it with the problems below, change one thing at a time.

**Never suggest:** downloading, finding or sharing game files, copies, dumps or someone else's title files; sending private title data or `.dmp` files to anyone; turning the antivirus off altogether; editing `Play-VIctory.cmd` or the code; turning on the **Experimental** tab to fix something.

## Where each setting lives

- **Folders** (game, data, cache): `local.cmd` in the program folder, keys `VICTORY_GAME_DIR`, `VICTORY_DATA_DIR`, `VICTORY_CACHE_DIR`. Change them in the launcher, **Folders** tab, **Change...** (**Back to default** forgets the choice), or run `START-HERE.cmd` again: it offers to change each folder. Changing data or cache does not move what is already there.
- **Picture, performance and controls**: `%LOCALAPPDATA%\victory\panel.json`, set in the launcher tabs. **Restore defaults** puts every choice back.
- **Log of the last game**: `%LOCALAPPDATA%\victory\logs\last-run.log` (Folders tab, **Open logs folder**). Each game replaces the previous one.
- **NVIDIA files (DLSS)**: `nvidia-sdk\Streamline\bin\x64`; Folders tab, **Download NVIDIA files**.
- **Super resolution**: Picture tab, **NVIDIA DLSS** (original default) or **Intel XeSS** (experimental), with an independent input-resolution mode. XeSS SR can run without frame generation; it needs signed Intel `libxess.dll` from SDK 3.0.2. The SDK chooses a compatible reconstruction quality for the actual render extent. Off uses the title's reconstruction.
- **Frame generation**: Performance tab, **Off**, **DLSS 2×–6×** (as far as your card goes, below), **XeSS 2×**, or experimental **XeSS adaptive**. Intel FG requires XeSS SR or standalone NGX DLSS SR and Intel's `libxess_fg.dll` and `libxell.dll`. HUD **Auto** uses separate UI when supported; **Interpolate** may affect the HUD. Deferred tagging is separately opt-in in the Experimental tab. XeSS disables competing NVIDIA FG, Reflex and Streamline's present proxy. Restart to apply XeSS options.
- **DLSS frame generation by card** (off until you choose it; hardware-accelerated GPU scheduling on):
  **RTX 50**: what NVIDIA gives (up to 4× or 6×). **RTX 40**: 2× to 6×; 3× and above is unofficial and unlocks by itself,
  in memory only (no file of NVIDIA's is changed). If a newer DLSS file does not match, you keep 2× and the log says why.
  **RTX 30 and 20**: unofficial, 2× to 6×, through **MFG Unlocker** by dashdogy (MIT, not NVIDIA's), which **Download
  NVIDIA files** also fetches from its author, after asking. It has its own menu (**F8** here; change it in that menu),
  and antivirus programs may flag it. To remove it, delete `%LOCALAPPDATA%\victory\mfg-unlocker`. Unofficial factors need a high base frame rate and add latency. To turn all
  of this off: `VICTORY_MFG_UNLOCK=0` in `local.cmd` (see [docs/dlss.md](docs/dlss.md)).
- **Intel SDK**: the launcher offers the official download if needed; `scripts\xess\fetch.ps1` installs SDK 3.0.2 into `third_party\xess\bin` (or use `VICTORY_XESS_DIR`). CLI: `victory play --xess-sr --dlss performance` for SR, add `--xess-fg` or `--xess-adaptive` for FG; `--xess-ui interpolate` and `--xess-defer-tag` are optional. BASE FPS counts rendered frames; GEN FPS is calculated from SDK present counts and is N/A for incomplete reports, not an assumed multiplier, physical scanout or latency measurement.
- Each `local.cmd` line looks like `@if not defined VICTORY_GAME_DIR set "VICTORY_GAME_DIR=D:\Games\my-copy"`. A variable already set in Windows wins over the file.

## The six most common problems

1. **Button says FIX FOLDERS, or a folder is missing.** Folders tab: the orange line says what is missing. Game folder: the one with the game's executable, from the player's own copy. Compatibility inputs are embedded; there is no title folder to set. Use **Change...** to select the game folder.
2. **Program files missing, `victory.exe` gone.** An antivirus may have quarantined it: restore it, or unzip the package again and check the zip's SHA-256 against the `.sha256` file.
3. **"No NVIDIA RTX card found" or a driver error.** Only NVIDIA RTX cards work. Install or update the driver at https://www.nvidia.com/drivers and restart. With two cards, pick the NVIDIA one under Performance, Graphics card.
4. **First start is slow or looks stuck.** The first start (and the first after a program or driver update) prepares shaders and can take several minutes. Do not close it.
5. **Game closes, freezes, or the picture is dark or wrong.** **Restore defaults**, keep **Experimental** off, close other programs (low free memory makes the PC stall), check the Folders tab is all green, play again, then **Copy diagnostic** and paste it in the chat.
6. **About 20 fps, or the CPU at 100 %.** Look at the RAM chip (under 16 GB is slow). Close the browser and other programs. In Task Manager, Performance, Memory, if "Committed" is near its limit, the system pagefile is too small: in Windows settings, Advanced system settings, Performance, Virtual memory, choose Windows-managed size on an SSD with free space, then restart. Use **Copy diagnostic** to report internal compatibility issues; the default compatibility inputs are already embedded.

## Larp engine (optional)

The launcher has an **Engine** choice on the **Picture** tab: **VIctory** (default) or **Larp** (GPL-3.0 community fork at [github.com/gamingwithhomie/larp](https://github.com/gamingwithhomie/larp)).

`Launcher.cmd` opens the native Rust launcher, which does not yet expose the Larp selector; use `Launcher-Legacy.cmd` to install and launch Larp.

- When **Larp** is picked, choose a version (**Latest** or a specific tag) and the **Console** (Series S or Series X). Your VIctory choices stay saved in `panel.json` untouched.
- Pressing **PLAY** downloads the FULL release zip from GitHub if missing, verifies its SHA-256 digest before extracting, and runs `series-s.cmd` or `series-x.cmd`.
- Installs live under `%LOCALAPPDATA%\victory\larp` (or `LARP_ROOT` in `local.cmd`). An existing flat install directly in that folder (`bin\larp.exe`) is detected and never deleted or overwritten.
- Installing a newer version copies `options.ini`, `controls.ini` and `game-dir.txt` from the newest installed version; if `game-dir.txt` is absent, it is written from `VICTORY_GAME_DIR`.
- When a newer tag than your newest installed version is out, the update card offers to install it. From a shell: `powershell -File scripts\larp.ps1 -List` (or `-Check`, `-Install latest`, `-Play`).
