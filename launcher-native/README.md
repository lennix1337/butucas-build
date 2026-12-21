# Native VIctory launcher

Windows GUI built with Rust, native Win32 controls and the shared
`victory-policy` launch-policy crate. No WPF or webview. The event loop is
idle until input arrives; policy evaluation runs only when preparing the
launch environment. The existing
`Play-VIctory.cmd` remains the backend, including its preload and memory
preflight. The optional native log view follows the backend child, keeps a
bounded tail, and does not launch the PowerShell log viewer.

Build from this directory with `cargo build --release --locked`. Copy
`target/release/victory-launcher.exe` to the repository's
`target/release/victory-launcher.exe`. The separate Cargo workspace and
lockfile are intentional: launcher dependencies must not invalidate the
engine's shader cache or rebuild its translation crates.

The public release workflow builds this standalone workspace with its
locked dependencies and packages the native executable beside victory.exe.
CI checks the launcher separately. Both entry points are included in the
release; no Rust toolchain is needed on the player's machine.

`Launcher.cmd` uses the native executable when present. The classic panel
remains accessible through `Launcher-Legacy.cmd` and the native panel's
Launcher clássico button. The native panel reads the same panel.json and
controls.txt, preserves unknown settings and changes control mappings only
when explicitly edited. Folder/cache/saves and the engine are unchanged.

First version: graphical options, performance options, control choices,
presets, diagnostics and folder overview are native. Larp installation,
XeSS verification, physical monitor-native validation, SDK downloads and
update workflows retain the classic panel. Folder and keyboard files can
also be opened for direct editing. The native launch path rejects unsupported
selections rather than silently changing picture settings.

### Frame Warp qualification (experimental)

In Experimental, select NVIDIA Frame Warp → Qualification only for native
NGX diagnostics. Select Series X, DLSS SR and the desired image mode; turn
FG and Reflex off explicitly. The launch keeps the selected resolution,
quality and effects. The game uses ordinary presentation; camera/UI proof
is not yet sufficient for actual gameplay Warp or Reflex 2.

Set `VICTORY_FRAME_WARP_LOCAL_DIR` to the absolute directory containing
your lawfully obtained qualified `nvngx_latewarp.dll` (310.7.0) in the
environment or in the untracked `local.cmd`, for example
`if not defined VICTORY_FRAME_WARP_LOCAL_DIR set "VICTORY_FRAME_WARP_LOCAL_DIR=D:\private\310.7.0"`.
The launcher passes the actual runtime request only in qualification mode.
The launcher checks size and SHA-256; the engine independently checks the
signature, actual adapter/driver and NGX-selected runtime. No DLL is
downloaded, copied or redistributed by the launcher. Packages without
native NGX do not support qualification. OFF is the default and leaves
the ordinary FG and Reflex options independent.
Qualification uses the diagnostic executable `target/diag/victory.exe`
through the same Jogar button (`Play-VIctory.cmd diag`), because the UI
probe is diagnostics-only. The binary must report its exact qualification
capability via `frame-warp-capability`; old diagnostic binaries are rejected.
Qualification also collects a distinct V2 submission receipt alongside the
run log. Normal Jogar still uses the release route.

Validation modes:

- `--print <output-file> [id=value ...]`: evaluate launch policy and write
  the environment without launching or changing settings.
- `--probe-ui`: open the native UI without activation and block launch,
  legacy transitions and settings writes, for UI and idle memory checks.

See the private machine's launcher measurements and synthetic backend smoke
test results in the external diagnostics directory. Do not put player
settings, game files or captured logs into this source tree.
