# Launcher Parity Spike: `launcher-native` vs `scripts/panel.ps1` (Larp & Retirement Roadmap)

> Status: design spike (no code modified; `Launcher-Legacy.cmd` and `scripts/panel.ps1` remain intact).
> Planned from commit `d4f1548b6` (2026-12-21).

## Context

`victory-launcher.exe` (`launcher-native/`, Rust + Win32 + `victory-policy`) is the default shipped launcher (`Launcher.cmd`, `.github/workflows/release.yml:49-50,65`). `scripts/panel.ps1` (1,686 lines, PowerShell/WPF) remains behind `Launcher-Legacy.cmd`, duplicating the policy mapping already owned by `crates/victory-policy/src/lib.rs:33-198` and carrying features not yet ported—most visibly the **Larp** engine selector documented in `HELP.md:34-44` and `AJUDA.md:69-79`.

Key baseline facts verified against the live tree:
- `launcher-native/src/ui.rs:318` already treats `larp.exe` as a running game in `game_running()`.
- `launcher-native/src/ui.rs:1434` rejects `engine != "victory"` with a prompt to open the classic launcher.
- `launcher-native/src/config.rs:1520-1540` marks four choices as classic-only (`engine=larp`, `res=monitor-native`, `sr=xess`, `fg=xess|xess-adaptive`).
- `launcher-native/src/config.rs:1520` (`classic_only_reason_for`) and `ui.rs:1264` (`legacy`) bounce those selections to `scripts/panel.ps1`.
- `scripts/larp.ps1` (710 lines) already exposes a `-File`-callable CLI (`-List`, `-Check`, `-Install`, `-Play`, `-Version`, `-SeriesS`, `-LarpRoot`) and hardened tag/path/HTTPS/SHA-256 checks.

---

## 1. Feature Parity Matrix

Status legend:
- `PORTED` — implemented in `launcher-native` with equivalent behavior.
- `PARTIAL` — exists in `launcher-native`, with a concrete delta noted.
- `MISSING` — only in `scripts/panel.ps1`.
- `RETIRE` — obsolete or intentionally dropped when retiring `scripts/panel.ps1`.

### 1.1 Structure, Shell & UX

| Feature | `scripts/panel.ps1` | `launcher-native/src/` | Status | Notes / Delta |
|---|---|---|---|---|
| 6 tabs (Picture/Performance/Controls/Experimental/Diagnostics/Folders) | `panel.ps1:242-246` | `ui.rs:67-86,419-428` | `PORTED` | Equivalent tab IDs 0–5 |
| 4 presets (Default/Quality/Performance/Ultrawide) | `panel.ps1:288-293` | `ui.rs:87-100`, `config.rs:1792` | `PORTED` | Native `PRESET_IDS` has 19 IDs (adds `framewarp` handling vs 18 in `panel.ps1:280`) |
| Single-instance guard | — | `ui.rs:2043` (`Local\VIctory.NativeLauncher`) | `PORTED` | Native-only improvement |
| Running game detection (`victory` / `larp`) | `panel.ps1:1344` (`Running`) | `ui.rs:300-318` (`game_running`) | `PORTED` | Both check `victory.exe` and `larp.exe` |
| Bilingual PT/EN auto-detection + `VICTORY_PANEL_LANG` | `panel.ps1:21-22` | `i18n.rs:1-82` | `PORTED` | Core chrome, `options.json`, self-update, the keybinding dialog and the log/crash view are bilingual |
| Window zoom (`Ctrl+`/`Ctrl-`/`Ctrl+0`) & `_zoom` persistence | `panel.ps1:303,777-783,1658-1662` | `theme.rs:69-80` | `PARTIAL` | Native uses Win32 DPI scaling; manual zoom override and `_zoom` key are not implemented |
| Tab shortcuts (`Ctrl+1..6`), `Enter` plays, `Esc` closes | `panel.ps1:752,1646-1657` | `ui.rs:2173` (`IsDialogMessageW`) | `PARTIAL` | Standard dialog focus/default button only; `Ctrl+1..6` tab shortcuts absent |
| Status strip chips (GPU / Driver / RAM / Folders / Build) | `panel.ps1:1265-1289` | `ui.rs:560-680` (Folders tab only) | `MISSING` | Native shows folder/NVIDIA status on tab 5, no always-visible top status strip |
| Low free-RAM check before play (`memcheck.ps1`) | `panel.ps1:35,1291-1299` | — | `MISSING` | Not called from native |
| Old driver (>400 days) & Windows 11 OS build checks | `panel.ps1:1258-1264,1311,1338` | — | `MISSING` | Native checks RTX name and HAGS (`ui.rs:330`), not OS build or driver date |
| Changed-from-default dot (`●`) & per-tab modified counter | `panel.ps1:837-841,860-865,1069` | `ui.rs:730-765` | `RETIRE` | WPF-specific visual flourish; native summary + Restore defaults cover usability |
| Animations & reduced-motion toggle (`ClientAreaAnimation`) | `panel.ps1:520-523,803-811` | — | `RETIRE` | WPF storyboard animations are not needed in Win32 native |
| Dry-run CLI (`-Print`, `-Preset`, `-Set`) | `panel.ps1:14,306-318,505-517` | `main.rs:33-63` (`--print <file> [id=val...]`) | `PARTIAL` | Native supports `--print <file>` and `id=val` overrides, not `-Preset` |
| UI screenshot capture (`-Shot`, `-Scale`, `-OpenTab`, `-Scroll`) | `panel.ps1:14,1668-1684` | `main.rs:35` (`--probe-ui`) | `PARTIAL` | Native supports `--probe-ui` (no-activate window show); no offscreen PNG dump flag |
| Launcher switch (`Launcher clássico`) | — | `ui.rs:429-435,1264-1283` | `PORTED` | Transitional bridge to `scripts/panel.ps1`; removed at retirement |
| Lossless Scaling launch (`lsfg`, `steam://rungameid/993090`) | `panel.ps1:32,185-187,1610` | — | `MISSING` | Present in `panel.ps1` only; absent from `launcher-native/options.json` |

### 1.2 Options, Policy & Persistence

| Feature | `scripts/panel.ps1` | `launcher-native/` | Status | Notes / Delta |
|---|---|---|---|---|
| Policy mapping (`console`/`res`/`sr`/`dlss`/`fg`/`reflex`/`water`/`rt`) | `panel.ps1:466-502` (`Vars`, `Streamline-Loaded`) | `crates/victory-policy/src/lib.rs:33-198` (`launcher_environment`) | `PORTED` | `panel.ps1` duplicates `victory-policy`; native is canonical |
| Console profiles (`series-s`, `series-x`) | `panel.ps1:122-124` | `options.json`, `config.rs:1181` (`is_x`) | `PORTED` | Native also exposes `ps5-pro` |
| Resolutions (`1080`, `1440`, `3440x1440`, `5120x1440`, `4k`) | `panel.ps1:125-131` | `options.json`, `config.rs:1434-1449` | `PORTED` | Identical keys |
| Monitor physical 1440p (`res=monitor-native`) validation | `panel.ps1:407-413` | `config.rs:1500-1507,1520-1540` | `MISSING` | Native bounces to `panel.ps1` |
| Super resolution (`sr=dlss|xess`) & DLSS modes/model/mip/aniso | `panel.ps1:133-156` | `options.json`, `config.rs:1450-1499` | `PARTIAL` | DLSS fully ported; `sr=xess` bounces to `panel.ps1` (no `libxess.dll` Authenticode check) |
| Intel XeSS-FG (`fg=xess|xess-adaptive`, `xessui`, `xessdefer`) | `panel.ps1:177-194,424-441` | `options.json`, `config.rs:1492-1499,1520-1540` | `MISSING` | Schema keys exist in `options.json`, but native blocks launch and bounces to `panel.ps1` |
| Ray tracing (`rt=0|1|native`), Reflex (`on|boost`), `tudo` | `panel.ps1:215-225` | `options.json`, `victory-policy/src/lib.rs` | `PORTED` | Identical keys |
| Frame Warp qualification (`framewarp=off|qualify`) | — | `options.json`, `config.rs:1183-1433` | `PORTED` | Native-only (absent in `panel.ps1`) |
| `light`, `water`, `hdr`, `screen`, `monitor`, `vsync`, `aspect`, `cap`, `fgui`, `lod`, `card` | `panel.ps1:157-205` | `options.json`, `ui.rs:253` (`add_devices`) | `PORTED` | Native also preserves disconnected saved `card`/`monitor` (`config.rs:730-744`) |
| `fps`, `stats`, `measure`, `log` | `panel.ps1:226-240` | `options.json`, `config.rs:937-1070` | `PORTED` | Native adds bounded in-window log viewer (`ui.rs:1630-1695,1752`) |
| Keyboard remapping (24 `VICTORY_KEY_*` binds, conflict check) | `panel.ps1:324-392,1087-1155` | `keybinds.rs:1-492`, `keybinds_dialog.rs:1-660` | `PORTED` | Both share `%LOCALAPPDATA%\victory\controls.txt` |
| `controls.txt` non-key options (`prompts`, `mouse`, `sens`, `inverty`) | `panel.ps1:325,366-392` | `config.rs:749-772,840-893` | `PORTED` | Native preserves comments and unknown lines |
| `panel.json` load/save & unknown-key preservation | `panel.ps1:19,296-305,909-914` | `config.rs:722-781,837-839,1556` | `PARTIAL` | Native preserves unknown keys (including `_larpVersion`, `_zoom`) on save/restore, but does not expose or update `_larpVersion` |
| F1 menu override reconciliation (`victory-settings.txt`) | — | `config.rs:489-713` | `PORTED` | Native-only sync with in-game F1 menu |
| `local.cmd` folder management (Game/Title/Data/Cache) | `panel.ps1:34,1159-1187` | `config.rs:122-480`, `ui.rs:560-680,1050-1100` | `PORTED` | Native matches `scripts/folders.ps1` validation |
| Restore defaults | `panel.ps1:934-942` | `ui.rs:1221-1262`, `config.rs:1556` | `PORTED` | Native refuses while game is running (protects `controls.txt`) |

### 1.3 Launch, Diagnostics, Updates & Larp

| Feature | `scripts/panel.ps1` | `launcher-native/src/` | Status | Notes / Delta |
|---|---|---|---|---|
| Launch `Play-VIctory.cmd` | `panel.ps1:1611-1635` (writes `panel-launch.cmd`) | `ui.rs:1480-1565` (direct env block) | `PORTED` | Native avoids generating an intermediate `panel-launch.cmd` |
| Crash recovery & `support-*.zip` surfacing | `panel.ps1:1538,1574` (status line only) | `config.rs:1080-1160`, `ui.rs:1719-1750` | `PORTED` | Native exceeds `panel.ps1` with crash view + zip detection |
| Redacted diagnostic report (`Copy diagnostic`) | `panel.ps1:1199-1205` (`Get-Diagnostic`) | `config.rs:1662-1768`, `ui.rs:1147-1179` | `PARTIAL` | Native omits the `larp: engine=..., version=..., installed=..., root=...` line added in `panel.ps1:1202` |
| Open `HELP.md` / `AJUDA.md`, `last-run.log`, logs dir, `local.cmd` | `panel.ps1:1239-1244` | `ui.rs:680-730,1215,1870` | `PORTED` | Native uses `i18n::Lang::help_file()` |
| Self-update check & apply (prebuilt GitHub Releases) | `panel.ps1:1431-1445,1469-1481` | `update.rs:1-696`, `ui.rs:1285-1405` | `PORTED` | Native uses WinHTTP directly and stages `self-update.ps1` via `-File` |
| Dev-checkout `git pull` + `cargo build` updater (`AskNewer`) | `panel.ps1:1349-1360,1482-1500` | — | `RETIRE` | Source builders use git directly; keeping a `panel-update.cmd` generator adds risk for no prebuilt benefit |
| **Larp engine selector (`engine=larp`) & version picker** | `panel.ps1:118-121,844-846,947-1052` | `ui.rs:1434` (blocked) | `MISSING` | Primary user-visible blocker to retiring `panel.ps1` |
| **Larp background release fetch & `larp-releases.json` cache** | `panel.ps1:949-966,1448-1458,1511-1528` | — | `MISSING` | No Larp HTTP/cache logic in `launcher-native` |
| **Larp update card (`UpdLarp`) & install** | `panel.ps1:742,1460-1468,1551-1564,1640` | — | `MISSING` | Note: `panel.ps1:1466` uses `-Command` string interpolation (must NOT be copied) |
| **Larp launch (`-Play -Version ... [-SeriesS]`)** | `panel.ps1:1584-1595` | `ui.rs:1434` (blocked) | `MISSING` | `panel.ps1:1589` already uses `-File` arguments |

### 1.4 Every `scripts/*.ps1` Call Made by `scripts/panel.ps1`

| Script called | `panel.ps1` site | `launcher-native` equivalent | Status |
|---|---|---|---|
| `scripts/folders.ps1` | `panel.ps1:34` (dot-sourced) | `config.rs:122-480,1662` (ported in Rust) | `PORTED` |
| `scripts/memcheck.ps1` | `panel.ps1:35,1291-1299` (dot-sourced) | none | `MISSING` |
| `scripts/larp.ps1` | `panel.ps1:36,1458,1463,1589` | none | `MISSING` |
| `scripts/trusted-path.ps1` | `panel.ps1:37,48` | inlined ACL check in `config.rs:965-1005` | `PORTED` |
| `scripts/measure.ps1` | `panel.ps1:48,1607` | `config.rs:947` (`measure_launch`) | `PORTED` |
| `scripts/measure-timing.ps1` | `panel.ps1:48` (trust-checked for `measure.ps1`) | `config.rs:949` (trust-checked) | `PORTED` |
| `scripts/get-nvidia-sdks.ps1` | `panel.ps1:1189,1616` | `ui.rs:1180-1205` (`download_nvidia`) | `PORTED` |
| `scripts/xess/fetch.ps1` | `panel.ps1:1195,1328` | none | `MISSING` |
| `scripts/self-update.ps1` | `panel.ps1:1476-1477` | `update.rs:274-305` (`stage_self_update_script`) | `PORTED` |

---

## 2. Larp Delegation Contract for `launcher-native`

**Design rule:** Do NOT reimplement Larp release downloads, SHA-256 verification, ZIP extraction, config carry-over, or save-junction linking in Rust. Reuse `scripts/larp.ps1` directly via PowerShell `-File`.

### 2.1 Existing `scripts/larp.ps1` `-File` Interface (`scripts/larp.ps1:8-16,693-710`)

```powershell
param(
    [switch]$List,
    [string]$Install,
    [switch]$Play,
    [string]$Version = 'latest',
    [switch]$SeriesS,
    [switch]$Check,
    [string]$LarpRoot
)
```

| Action | Arguments (`-File` invocation) | Current stdout / exit contract |
|---|---|---|
| List releases + installed | `-NoProfile -ExecutionPolicy Bypass -File <root>\scripts\larp.ps1 -List [-LarpRoot <dir>]` | Plain text lines (`<tag padded 12>  <date padded 10>  [latest, installed, flat, prerelease]`), or `No Larp versions installed (offline).` / `No Larp releases found.`. Exit `0`. On network failure writes a warning and still lists installed versions. |
| Check update status | `-NoProfile -ExecutionPolicy Bypass -File <root>\scripts\larp.ps1 -Check [-LarpRoot <dir>]` | Single plain-text line: `Larp: installed <tag\|none>, latest <tag\|unknown> (up to date\|update available\|not installed\|offline)`. Exit `0`. |
| Install release | `-NoProfile -ExecutionPolicy Bypass -File <root>\scripts\larp.ps1 -Install <tag\|latest> [-LarpRoot <dir>]` | Progress text on stdout; verifies HTTPS, asset filename, `sha256:` digest, zip-slip bounds, carries over `options.ini`, `controls.ini`, `game-dir.txt`. Exit `0` on success, non-zero on error/throw. |
| Play (installs if missing) | `-NoProfile -ExecutionPolicy Bypass -File <root>\scripts\larp.ps1 -Play -Version <tag\|latest\|installed> [-SeriesS] [-LarpRoot <dir>]` | Installs if missing, ensures `game-dir.txt`, links VIctory saves via junctions (`Link-LarpSaves`, `larp.ps1:618`), runs `series-s.cmd` or `series-x.cmd`, forwards `exit $LASTEXITCODE`. |

**Output format finding:** `scripts/larp.ps1` does **not** emit JSON for `-List` or `-Check` today. Adding a small optional `-Json` switch to `-List` / `-Check` in the follow-up implementation plan is preferable to fragile regex parsing of padded columns, and remains backwards-compatible with existing CLI callers. (Fallback if `larp.ps1` is left untouched: parse `-List` rows strictly and validate every parsed tag with `is_safe_larp_tag`.)

### 2.2 Security Invariants (No `-Command` Interpolation)

1. **Absolute PowerShell path:** Always spawn `%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe` (never bare `"powershell.exe"` via `PATH`).
2. **Never use `-Command`:** Pass every parameter as an individual `OsString` element after `-File <root>\scripts\larp.ps1`. This eliminates the `-Command` interpolation used by `scripts/panel.ps1:1460-1466` (`Start-LarpInstall`). For `-Install`, run inside a child console window (or redirect stdout/stderr into the launcher's log pane) without shell-interpolating `$tag`.
3. **Strict tag validation matching `Test-LarpSafeTag` (`scripts/larp.ps1:268-276`):**
   - Do **not** reuse `update::is_valid_tag` (`launcher-native/src/update.rs:219-224`), because it allows `+`, `..`, and leading/trailing `.`.
   - Implement `is_safe_larp_tag(tag: &str) -> bool`:
     - non-empty, `tag != "." && tag != ".."`, does not start or end with `.`, does not contain `..`, does not contain `/`, `\`, or `:`, and every byte is ASCII `[A-Za-z0-9._-]`.
   - For `-Version`, accept only `"latest"`, `"installed"`, or a tag passing `is_safe_larp_tag`. For `-Install`, accept only `"latest"` or a tag passing `is_safe_larp_tag`.
4. **Refuse unsafe states:** Do not invoke `-Install` or `-Play` while `game_running()` (`victory.exe` or `larp.exe`) is true, and never mutate or delete a flat install (`bin\larp.exe` directly under `LARP_ROOT`).
5. **Non-blocking UI:** Run `-List` / `-Check` on a background thread and post results via `PostMessageW` (same pattern as `update.rs` / `WM_UPDATE_CHECK_DONE` at `ui.rs:61,1310-1325`). Cache results in `%LOCALAPPDATA%\victory\larp-releases.json` for offline display.
6. **Note on existing `-Command` sites:** `ui.rs:1192-1200` (`download_nvidia`) and `config.rs:945-985` (`measure_launch`) still use `-Command`; those are outside Larp's scope and should not be copied as a template for Larp.

### 2.3 `panel.json` & `victory-policy` Compatibility

- Preserve `engine` (`"victory"` | `"larp"`) and `_larpVersion` (default `"latest"`, validated via `is_safe_larp_tag`) in `%LOCALAPPDATA%\victory\panel.json`.
- When `engine == "larp"`:
  - Do **not** run `victory-policy::launcher_environment`, `config::validate_for` (for VIctory-only rules like RTX/HAGS/DLSS/XeSS/SDK), or `reconcile_menu_file` on play.
  - Keep all VIctory-only keys intact in `panel.json` so switching back to `"victory"` restores them unchanged.
  - Pass only `console` (`-SeriesS` when `console == "series-s"`, omitted for Series X) and `_larpVersion` to `scripts/larp.ps1 -Play`.
  - Include `larp: engine=..., version=..., installed=..., root=...` (masked via `mask_text`) in `config::diagnostic_report` (`config.rs:1662-1768`).

---

## 3. Keep vs Retire Criteria for `scripts/panel.ps1`

**Must keep (port before retiring `panel.ps1`):**
- Larp engine selector, version picker, background release list/check, install, play, and diagnostic line (`engine=larp`).
- XeSS SR/FG launch validation, Authenticode signature check for `libxess.dll` (`CN=Intel Corporation`), and `scripts/xess/fetch.ps1` button.
- `res=monitor-native` physical 1440p dimension check (width divisible by 8 in `[2560, 7680]`, height `1440`).
- Pre-play RAM headroom check (port `scripts/memcheck.ps1` logic or invoke it read-only) and driver-age / Windows-11 build warning.

**Intentionally drop (`RETIRE`):**
- WPF storyboard animations, palm hero SVG, and reduced-motion hooks.
- Per-row default dots (`●`) and per-tab modified counters (summary + Restore defaults already cover this).
- Dev-checkout `git pull` + `cargo build` updater (`AskNewer` / `panel-update.cmd`).
- `panel-launch.cmd` intermediate script generation (native passes env vars directly).
- Duplicate `Vars` / `Streamline-Loaded` mapping in `panel.ps1:466-502` (`victory-policy` is canonical).
- `Launcher clássico` bridge button (`ui.rs:429-435,1264-1283`) once retirement gate passes.

**Needs maintainer decision:**
- `lsfg` (Lossless Scaling Steam shortcut, `panel.ps1:185-187,1610`).
- Manual zoom override (`_zoom`, `Ctrl+`/`Ctrl-`/`Ctrl+0`) and `Ctrl+1..6` tab shortcuts.
- `--preset` flag on `--print` and offscreen PNG `-Shot` mode (for CI visual regression checks).

---

## 4. Phased Follow-Up Plans

1. **Plan A — Larp delegation in `launcher-native` (prereq for retirement):**
   - Optional `-Json` flag on `scripts/larp.ps1 -List` / `-Check` (backwards-compatible).
   - Add `launcher-native/src/larp.rs` with `is_safe_larp_tag`, absolute System32 `powershell.exe -File` spawning, background fetch + `larp-releases.json` cache, `_larpVersion` persistence, and `engine == "larp"` UI panel + diagnostic line.
2. **Plan B — XeSS & `monitor-native` parity:**
   - Port `libxess.dll` Authenticode check (`CN=Intel Corporation`), `scripts/xess/fetch.ps1` trigger, and `monitor-native` 1440p monitor bounds check into `launcher-native/src/config.rs` + `ui.rs`.
   - Remove the remaining `classic_only_reason_for` redirects.
3. **Plan C — System checks:**
   - Add Windows 11 build check, >400-day NVIDIA driver warning, and RAM headroom check (mirroring `scripts/memcheck.ps1`).
4. **Plan D — Retirement & doc cleanup:**
   - Remove `Launcher-Legacy.cmd`, `scripts/panel.ps1`, and the `LEGACY` button in `ui.rs`.
   - Update `.github/workflows/release.yml:67` (`test -f Launcher-Legacy.cmd`) and remove the `Launcher-Legacy.cmd` caveat from `HELP.md`, `AJUDA.md`, and `README.md`.

---

## 5. Retirement Gate for `Launcher-Legacy.cmd` + `scripts/panel.ps1`

Do **not** delete `Launcher-Legacy.cmd` or `scripts/panel.ps1` until **all** of the following hold:
1. Every `MISSING` item marked "keep" in §3 is implemented in `launcher-native` and verified with offline tests (`cargo test --manifest-path launcher-native/Cargo.toml --locked`).
2. `launcher-native` has zero remaining calls to `scripts/panel.ps1` and `classic_only_reason_for` is removed.
3. End-to-end manual check on Windows confirms:
   - Larp `-List`/`-Check`, `-Install <tag>`, and `-Play` (Series S & Series X) work via `-File` with zero `-Command` usage, preserving `panel.json` VIctory settings and linking saves.
   - XeSS SR/FG and `monitor-native` validation pass/reject correctly.
   - `Copy diagnostic` outputs the `larp:` line with usernames/paths masked.
4. Maintainer signs off on the open questions below.
5. `release.yml` packaging check and `HELP.md`/`AJUDA.md`/`README.md` are updated in the same commit as the deletion.

---

## 6. Open Questions for the Maintainer

1. **Lossless Scaling (`lsfg`)**: Should `launcher-native` port the `steam://rungameid/993090` launch toggle from `panel.ps1:185-187,1610`, or drop it?
2. **`scripts/larp.ps1 -Json`**: Approved to add an optional `-Json` switch to `-List` and `-Check` so Rust avoids parsing padded plain-text tables?
3. **Experimental / Diagnostics tabs**: Beyond `rt`, `reflex`, `framewarp`, `tudo`, `xessdefer`, `fps`, `stats`, `measure`, and `log`, are any `panel.ps1` behaviors (e.g., `Ctrl+`/`Ctrl-` `_zoom`, `Ctrl+1..6`, `-Shot` offscreen PNG) required before retiring `panel.ps1`?
4. **Always-visible status strip**: Should `launcher-native` add the top GPU/Driver/RAM/Folders/Build chip strip (`panel.ps1:1265-1289`), or is showing warnings in the status line + Folders tab sufficient?
5. **Pre-retirement window**: Should `Launcher-Legacy.cmd` stay shipped for one release tag after Plan A–C land as a fallback?
