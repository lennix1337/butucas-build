@echo off
setlocal EnableExtensions DisableDelayedExpansion
set "play_self=%~f0"
set "play_arg=%~1"
set "diag="
if /i "%~1"=="diag" set "diag=1"
if not "%~1"=="" if /i not "%~1"=="pareto-residency" if not defined diag (
  echo Usage: Play-VIctory.cmd [pareto-residency^|diag] 1>&2
  echo   diag: the diagnostics build, its log in %%VICTORY_DATA_DIR%%\last-diag.log 1>&2
  exit /b 2
)
rem local.cmd (not in Git): this PC's own paths, for example: if not defined VICTORY_GAME_DIR set "VICTORY_GAME_DIR=D:\somewhere"
if exist "%~dp0local.cmd" call "%~dp0local.cmd"
if not defined VICTORY_DATA_DIR if exist "%~dp0target\release\PREBUILT" set "VICTORY_DATA_DIR=%LOCALAPPDATA%\victory\data"
if not defined VICTORY_DATA_DIR set "VICTORY_DATA_DIR=D:\VIctory-data\data"
rem Keep one writer for this session, including preload and preflight.
set "run_log=%VICTORY_LOG_FILE%"
if not defined run_log set "run_log=%VICTORY_DATA_DIR%\last-play.log"
if defined diag if /i not "%VICTORY_LAUNCHER_FRAME_WARP%"=="qualify" set "run_log=%VICTORY_DATA_DIR%\last-diag.log"
if "%VICTORY_PRELOAD_ONLY%"=="1" set "run_log=%VICTORY_DATA_DIR%\last-preload.log"
for %%i in ("%run_log%") do if not exist "%%~dpi." mkdir "%%~dpi."
> "%run_log%" echo VIctory launcher started. || exit /b 2
rem Said on the console and in the log: a VICTORY_TITLE_DIR given on purpose does not reach the game (see :play).
if defined VICTORY_TITLE_DIR echo VICTORY_TITLE_DIR is not passed on: the title facts are the executable's own.
if defined VICTORY_TITLE_DIR >> "%run_log%" echo VICTORY_TITLE_DIR is not passed on: the title facts are the executable's own.
if "%VICTORY_LOG_WINDOW%"=="1" start "VIctory log" powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\tail-log.ps1" -Path "%run_log%"
set "VICTORY_LOG_FILE="
set "victory_run_started="
call :play >> "%run_log%" 2>&1
set "victory_run_rc=%errorlevel%"
if defined victory_run_started if not "%victory_run_rc%"=="0" if exist "%~dp0scripts\zip-logs.ps1" if not "%VICTORY_SUPPORT_ZIP%"=="0" powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\zip-logs.ps1" -LogPath "%run_log%" -CacheDir "%VICTORY_CACHE_DIR%"
exit /b %victory_run_rc%

:play
if not defined VICTORY_GAME_DIR set "VICTORY_GAME_DIR=%~dp0game"
set "game_exe=%VICTORY_GAME_DIR%\game_scarlett_master.exe"
if not exist "%game_exe%" set "game_exe=%VICTORY_GAME_DIR%\gta6.exe"
if not exist "%game_exe%" (
  echo Set VICTORY_GAME_DIR ^(local.cmd^) to the folder of your own legally obtained copy, with the title's executable. 1>&2
  exit /b 2
)
set "runner=%~dp0victory-3d-rtx-pareto-residency.exe"
if not exist "%runner%" set "runner=%~dp0target\release\victory.exe"
if defined diag set "runner=%~dp0target\diag\victory.exe"
rem VICTORY_RUNNER: an exe of its own (capture.sh runs the copy it made when the run was asked for).
if defined VICTORY_RUNNER set "runner=%VICTORY_RUNNER%"
if /i "%VICTORY_LAUNCHER_FRAME_WARP%"=="qualify" (
  if not defined diag (echo Frame Warp qualification requires the diagnostic runner. 1>&2 & exit /b 2)
  set "runner=%~dp0target\diag\victory.exe"
)
if not exist "%runner%" (
  echo No %runner%. Build it: cargo build --release --locked -p victory 1>&2
  echo   ^(set VICTORY_REPLACE_PACK_DIR to the folder of replacement programs first, where there is one^) 1>&2
  echo   or, for diag: cargo build --locked --profile diag -p victory --features diagnostics 1>&2
  exit /b 2
)
if /i "%VICTORY_LAUNCHER_FRAME_WARP%"=="qualify" (
  "%runner%" frame-warp-capability
  if errorlevel 1 (echo Diagnostic runner lacks native Frame Warp qualification. 1>&2 & exit /b 2)
)
rem VICTORY_TUDO=1: the set that is compiled and not run yet, on together (scripts\tudo.cmd; Play-VIctory-tudo.cmd sets it).
if "%VICTORY_TUDO%"=="1" call "%~dp0scripts\tudo.cmd"
rem The speed defaults, one file for this launcher and `victory play` (apps\victory\play-defaults.txt): what is set in the shell wins.
if not exist "%~dp0apps\victory\play-defaults.txt" (
  echo No %~dp0apps\victory\play-defaults.txt 1>&2
  exit /b 2
)
for /f "usebackq eol=# tokens=1* delims==" %%a in ("%~dp0apps\victory\play-defaults.txt") do if not defined %%a set "%%a=%%b"
rem F1 settings menu persistence: shared override file and restart contract.
if not defined VICTORY_MENU_FILE if defined LOCALAPPDATA set "VICTORY_MENU_FILE=%LOCALAPPDATA%\victory\victory-settings.txt"
if not defined VICTORY_MENU_PLAY set "VICTORY_MENU_PLAY=%play_self%"
if not defined VICTORY_MENU_ARGS set "VICTORY_MENU_ARGS=%play_arg%"
set "menu_has_console="
set "menu_has_res="
set "menu_has_sr="
set "menu_has_dlss="
set "menu_has_fg="
set "menu_has_fps="
if defined VICTORY_MENU_FILE if exist "%VICTORY_MENU_FILE%" call :load_menu_file
call :apply_menu_choices
rem Native launcher selections take precedence over local.cmd/tudo/defaults/F1 overrides.
rem An absent marker preserves CLI and classic launcher behavior.
if /i "%VICTORY_LAUNCHER_FRAME_WARP%"=="off" (
  set "VICTORY_FRAME_WARP_RUNTIME_DIR="
  set "VICTORY_FRAME_WARP_CAMERA_RECEIPTS=0"
  set "VICTORY_FRAME_WARP_UI_PROBE=0"
)
if /i "%VICTORY_LAUNCHER_FRAME_WARP%"=="qualify" (
  if not defined VICTORY_LAUNCHER_FRAME_WARP_DIR (echo Frame Warp qualification requires a local runtime directory. 1>&2 & exit /b 2)
  if not exist "%VICTORY_LAUNCHER_FRAME_WARP_DIR%\nvngx_latewarp.dll" (echo Frame Warp runtime missing. 1>&2 & exit /b 2)
  set "VICTORY_CONSOLE=series-x"
  set "VICTORY_FRAME_WARP_RUNTIME_DIR=%VICTORY_LAUNCHER_FRAME_WARP_DIR%"
  set "VICTORY_FRAME_WARP_CAMERA_RECEIPTS=1"
  set "VICTORY_FRAME_WARP_UI_PROBE=1"
  set "VICTORY_DLSS=ngx"
  set "VICTORY_FRAMEGEN=0"
  set "VICTORY_FRAMEGEN_X="
  set "VICTORY_FRAME_GEN=0"
  set "VICTORY_FRAME_GEN_FRAMES="
  set "VICTORY_DLSS_G=0"
  set "VICTORY_STREAMLINE_PRESENT=0"
  set "VICTORY_STREAMLINE_DIR="
  set "VICTORY_DLSS_RR=0"
  set "VICTORY_REFLEX=off"
  set "VICTORY_XESS_FG=0"
  set "VICTORY_XESS_SR=0"
  set "VICTORY_XESS_ADAPTIVE=0"
  set "VICTORY_XESS_DEFER_TAG=0"
  set "VICTORY_LOG=info"
)
rem The console the title sees: series-s (what is measured), series-x or ps5-pro (series-x with more detail). Launcher.cmd sets this and the rest of a player's choices.
if "%VICTORY_RT_HOST%"=="1" if not defined VICTORY_CONSOLE set "VICTORY_CONSOLE=series-x"
if not defined VICTORY_CONSOLE set "VICTORY_CONSOLE=series-s"
rem Host DXR 1.1 ray tracing (VICTORY_RT_HOST=1) replaces the console BVH builder. Its programs are the replacement
rem shaders packed at build time (VICTORY_REPLACE_PACK_DIR) or, in an executable without them, the ones the preload below
rem translates from the title's files (VICTORY_RT_AUTO=1). Where a walk is left over it stays off, and the log says so.
if "%VICTORY_RT_HOST%"=="1" (
  if not "%VICTORY_RT_HOST_ROOT_CBV%"=="1" set "VICTORY_ROOT_CBV=0"
  set "VICTORY_BVH_BUILDER=0"
)
if not defined VICTORY_CACHE_DIR if exist "%~dp0target\release\PREBUILT" set "VICTORY_CACHE_DIR=%LOCALAPPDATA%\victory\cache"
if not defined VICTORY_CACHE_DIR set "VICTORY_CACHE_DIR=D:\VIctory-data\cache-pareto"
rem The title's facts and files are in the executable. A VICTORY_TITLE_DIR saved by an earlier launcher (local.cmd) must
rem not put an older copy in their place: it is not passed on. A measuring run that means another folder (facts not yet in
rem the executable, VICTORY_JOB_TIMES) names it in VICTORY_TITLE_DIR_DEV.
set "VICTORY_TITLE_DIR=%VICTORY_TITLE_DIR_DEV%"
if exist "%~dp0target\release\PREBUILT" (
  rem The folder first: an older exe (a self-update that failed) wants it, a newer one ignores it.
  "%runner%" check-title "%~dp0." "%game_exe%"
  if errorlevel 1 exit /b 2
)
rem The builder's memory switches only with the builder: with it off they cost the frame 7 ms (bis-bvhoff 40.0 ms against 47.0, RT off).
if "%VICTORY_BVH_BUILDER%"=="1" if not defined VICTORY_BVH_ONE_ARENA set "VICTORY_BVH_ONE_ARENA=1"
if "%VICTORY_BVH_BUILDER%"=="1" if not defined VICTORY_BVH_FAST_MEM set "VICTORY_BVH_FAST_MEM=1"
if "%VICTORY_BVH_BUILDER%"=="1" if not defined VICTORY_BVH_SIZES_SYNC set "VICTORY_BVH_SIZES_SYNC=1"
if "%VICTORY_BVH_BUILDER%"=="1" if not defined VICTORY_BVH_SIZE_PREFIX set "VICTORY_BVH_SIZE_PREFIX=1"
if "%VICTORY_BVH_BUILDER%"=="1" if not defined VICTORY_BVH_FAULTS_ALL set "VICTORY_BVH_FAULTS_ALL=16384"
if "%VICTORY_BVH_BUILDER%"=="1" if not defined VICTORY_MEMORY_FAULT_PER_FRAME set "VICTORY_MEMORY_FAULT_PER_FRAME=2048"
rem NVIDIA DLSS serves the title's FSR upscaler, 960x540 up to 1920x1080, straight through NGX (needs scripts/dlss/fetch.sh before the build; VICTORY_DLSS=0: the title's FSR).
rem VICTORY_DLSS=1 is the Streamline path instead (sl.interposer.dll in VICTORY_STREAMLINE_DIR; without it DLSS stays off and the title's FSR runs, some 7 ms of the frame slower).
rem A release package (target\release\PREBUILT) has no NGX linked: DLSS goes through Streamline, loaded from NVIDIA's files at run time.
if not defined VICTORY_DLSS if exist "%~dp0target\release\PREBUILT" set "VICTORY_DLSS=1"
if not defined VICTORY_DLSS set "VICTORY_DLSS=ngx"
rem Streamline (frame generation, Reflex): the copy scripts/streamline/fetch.sh put in third_party.
if not defined VICTORY_STREAMLINE_DIR if exist "%~dp0third_party\streamline\bin\x64\sl.interposer.dll" set "VICTORY_STREAMLINE_DIR=%~dp0third_party\streamline\bin\x64"
rem Where Get-NVIDIA-DLSS.cmd / setup put NVIDIA's Streamline files (a source checkout's third_party copy wins).
if not defined VICTORY_STREAMLINE_DIR if exist "%~dp0nvidia-sdk\Streamline\bin\x64\sl.interposer.dll" set "VICTORY_STREAMLINE_DIR=%~dp0nvidia-sdk\Streamline\bin\x64"
rem Intel XeSS 3.0.2: independent SR and frame generation selection.
if not defined VICTORY_XESS_DIR if exist "%~dp0third_party\xess\bin\libxess_fg.dll" set "VICTORY_XESS_DIR=%~dp0third_party\xess\bin"
if not defined VICTORY_XESS_DIR if exist "%~dp0third_party\xess\bin\libxess.dll" set "VICTORY_XESS_DIR=%~dp0third_party\xess\bin"
if "%VICTORY_XESS_SR%"=="1" (
  set "VICTORY_DLSS=0"
  set "VICTORY_FRAMEGEN=0"
  set "VICTORY_FRAME_GEN=0"
  set "VICTORY_REFLEX=0"
  set "VICTORY_STREAMLINE_PRESENT=0"
  set "VICTORY_DLSS_RR=0"
  if not exist "%VICTORY_XESS_DIR%\libxess.dll" (echo XeSS SR runtime missing. Run scripts\xess\fetch.ps1. 1>&2 & exit /b 2)
)
if "%VICTORY_XESS_FG%"=="1" (
  set "VICTORY_FRAMEGEN=0"
  set "VICTORY_FRAME_GEN=0"
  set "VICTORY_REFLEX=0"
  set "VICTORY_STREAMLINE_PRESENT=0"
  set "VICTORY_DLSS_RR=0"
  if not defined VICTORY_DLSS_DIR if exist "%~dp0third_party\dlss\lib\Windows_x86_64\rel\nvngx_dlss.dll" set "VICTORY_DLSS_DIR=%~dp0third_party\dlss\lib\Windows_x86_64\rel"
  if not defined VICTORY_DLSS_DIR if exist "%~dp0third_party\streamline\bin\x64\nvngx_dlss.dll" set "VICTORY_DLSS_DIR=%~dp0third_party\streamline\bin\x64"
  if not exist "%VICTORY_XESS_DIR%\libxess_fg.dll" (echo XeSS-FG runtime missing. Run scripts\xess\fetch.ps1. 1>&2 & exit /b 2)
  if not exist "%VICTORY_XESS_DIR%\libxell.dll" (echo XeLL runtime missing. Run scripts\xess\fetch.ps1. 1>&2 & exit /b 2)
)
rem where the time goes: lines only a diagnostics build prints
if defined diag if not defined VICTORY_REFRESH_SPLIT set "VICTORY_REFRESH_SPLIT=1"
if defined diag if not defined VICTORY_WAIT_SPLIT set "VICTORY_WAIT_SPLIT=1"
if defined diag if not defined VICTORY_DSTORAGE_STATS set "VICTORY_DSTORAGE_STATS=1"
if not defined VICTORY_DLSS_MODE set "VICTORY_DLSS_MODE=performance"
if defined diag if not defined VICTORY_LOG if not defined RUST_LOG set "VICTORY_LOG=info"
if not defined VICTORY_LOG if not defined RUST_LOG set "VICTORY_LOG=warn"
call :sync_menu_vars
rem VICTORY_PRELOAD_ONLY=1: translate every shader and build the known pipelines with this start's
rem settings (they are part of the translations' key), then stop without starting the game.
rem capture.sh does it before a run whose exe or switches were not preloaded yet.
if "%VICTORY_PRELOAD_ONLY%"=="1" goto preload_only
rem VICTORY_PRELOAD=1: requested by the F1 menu ("PRELOAD SHADERS"), run a full preload then start the game.
if "%VICTORY_PRELOAD%"=="1" (
  set "VICTORY_PRELOAD="
  if not exist "%VICTORY_DATA_DIR%" mkdir "%VICTORY_DATA_DIR%"
  title VIctory - preload
  call "%runner%" preload "%VICTORY_GAME_DIR%"
  if errorlevel 1 echo Preload stopped ^(code %errorlevel%^); starting with what was cached.
  title VIctory
) else if not "%VICTORY_PRELOAD_AUTO%"=="0" (
  if not exist "%VICTORY_DATA_DIR%" mkdir "%VICTORY_DATA_DIR%"
  title VIctory - preload
  call "%runner%" preload --if-needed "%VICTORY_GAME_DIR%" 2> "%VICTORY_DATA_DIR%\last-preload-auto.log"
  if errorlevel 1 echo Preload stopped (code %errorlevel%; see %VICTORY_DATA_DIR%\last-preload-auto.log^); starting with what was cached.
  title VIctory
)
rem Memory may be cleaned before the game starts (scripts\clean-memory.ps1: active matching runner blocks cleanup,
rem working sets trimmed, the modified list written, the low-priority standby purged; the last two need
rem an elevated shell). A run that started right after a preload paged hard (base-a-1128-1329, p95 60.5 ms).
rem VICTORY_CLEAN_MEMORY=auto (default) skips cleaning when physical and commit headroom are ample.
rem 0 leaves memory alone; 1 keeps unconditional cleanup for measured comparisons.
if not defined VICTORY_CLEAN_MEMORY set "VICTORY_CLEAN_MEMORY=auto"
if /i "%VICTORY_CLEAN_MEMORY%"=="auto" (
  powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\clean-memory.ps1" -Runner "%runner%" -IfLow
  if errorlevel 1 exit /b 2
) else if not "%VICTORY_CLEAN_MEMORY%"=="0" (
  powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\clean-memory.ps1" -Runner "%runner%"
  if errorlevel 1 exit /b 2
)
set "victory_run_started=1"
rem The UI recording IDs must join actual submitted groups and fences. Arm
rem this sidecar only for the game, never the separate preload process.
if /i "%VICTORY_LAUNCHER_FRAME_WARP%"=="qualify" (
  set "VICTORY_WORKLOAD_RECEIPT=%run_log%.warp-%RANDOM%-%RANDOM%.v2"
  set "VICTORY_WORKLOAD_PSO_IDENTITY=1"
  set "VICTORY_WORKLOAD_DELAY_MS=0"
  set "VICTORY_WORKLOAD_FULL=0"
)
"%runner%" run "%game_exe%" --console %VICTORY_CONSOLE% --execute
exit /b %errorlevel%

:preload_only
"%runner%" preload "%VICTORY_GAME_DIR%"
exit /b %errorlevel%

:load_menu_file
rem Filter lines in PowerShell so quotes and cmd.exe metacharacters never reach cmd.exe expansion.
for /f "usebackq delims=" %%L in (`powershell -NoProfile -ExecutionPolicy Bypass -Command "foreach ($l in [IO.File]::ReadLines($env:VICTORY_MENU_FILE)) { if ($l -match '^\s*(VICTORY_[A-Z0-9_]+)\s*=(.*)$' -and $l -notmatch '[\x22\x25\x26\x3c\x3e\x5e\x7c\r\n]') { $Matches[1] + '=' + $Matches[2] } }"`) do call :parse_menu_line "%%L"
exit /b 0

:parse_menu_line
set "menu_line=%~1"
if not defined menu_line exit /b 0
set "menu_k="
set "menu_v="
for /f "tokens=1* delims==" %%a in ("%menu_line%") do (
  set "menu_k=%%a"
  set "menu_v=%%b"
)
if not defined menu_k exit /b 0
if "%menu_line%"=="%menu_k%" exit /b 0
if not "%menu_k: =%"=="%menu_k%" exit /b 0
if /i not "%menu_k:~0,8%"=="VICTORY_" exit /b 0
if /i "%menu_k%"=="VICTORY_MENU_FILE" exit /b 0
if /i "%menu_k%"=="VICTORY_MENU_PLAY" exit /b 0
if /i "%menu_k%"=="VICTORY_MENU_ARGS" exit /b 0
if /i "%menu_k:~0,17%"=="VICTORY_LAUNCHER_" exit /b 0
if /i "%menu_k%"=="VICTORY_MENU_CONSOLE" set "menu_has_console=1"
if /i "%menu_k%"=="VICTORY_MENU_RES" set "menu_has_res=1"
if /i "%menu_k%"=="VICTORY_MENU_SR" set "menu_has_sr=1"
if /i "%menu_k%"=="VICTORY_MENU_DLSS" set "menu_has_dlss=1"
if /i "%menu_k%"=="VICTORY_MENU_FRAMEGEN" set "menu_has_fg=1"
if /i "%menu_k%"=="VICTORY_MENU_FPS" set "menu_has_fps=1"
set "%menu_k%=%menu_v%"
exit /b 0

:apply_menu_choices
if defined menu_has_console (
  if /i "%VICTORY_MENU_CONSOLE%"=="series-s" (
    set "VICTORY_CONSOLE=series-s"
    set "VICTORY_NATIVE_1440P="
    set "VICTORY_RENDER_1080P="
    set "VICTORY_DISPLAY_WIDE="
  ) else if /i "%VICTORY_MENU_CONSOLE%"=="series-x" (
    set "VICTORY_CONSOLE=series-x"
  ) else if /i "%VICTORY_MENU_CONSOLE%"=="ps5-pro" (
    set "VICTORY_CONSOLE=ps5-pro"
  )
)
if defined menu_has_res if /i not "%VICTORY_CONSOLE%"=="series-s" (
  if /i "%VICTORY_MENU_RES%"=="1440" (
    set "VICTORY_NATIVE_1440P=1"
    set "VICTORY_RENDER_1080P="
    set "VICTORY_DISPLAY_WIDE="
  ) else if /i "%VICTORY_MENU_RES%"=="1080to1440" (
    set "VICTORY_NATIVE_1440P="
    set "VICTORY_RENDER_1080P=1"
    set "VICTORY_DISPLAY_WIDE="
  ) else if /i "%VICTORY_MENU_RES%"=="4k" (
    set "VICTORY_NATIVE_1440P="
    set "VICTORY_RENDER_1080P="
    set "VICTORY_DISPLAY_WIDE="
  ) else if /i "%VICTORY_MENU_RES%"=="wide" (
    set "VICTORY_NATIVE_1440P=1"
    set "VICTORY_RENDER_1080P="
    set "VICTORY_DISPLAY_WIDE=5120x1440"
  ) else if /i "%VICTORY_MENU_RES%"=="ultrawide" (
    set "VICTORY_NATIVE_1440P=1"
    set "VICTORY_RENDER_1080P="
    set "VICTORY_DISPLAY_WIDE=3440x1440"
  )
)
if defined menu_has_console if /i not "%VICTORY_CONSOLE%"=="series-s" if not defined menu_has_res (
  if not defined VICTORY_NATIVE_1440P if not defined VICTORY_RENDER_1080P if not defined VICTORY_DISPLAY_WIDE set "VICTORY_NATIVE_1440P=1"
)
if defined menu_has_fps call :apply_menu_fps
if defined menu_has_sr call :apply_menu_upscale
if not defined menu_has_sr if defined menu_has_dlss call :apply_menu_upscale
if not defined menu_has_sr if not defined menu_has_dlss if defined menu_has_fg call :apply_menu_upscale
exit /b 0

:apply_menu_fps
if not defined VICTORY_MENU_FPS exit /b 0
if "%VICTORY_MENU_FPS:~0,1%"=="0" exit /b 0
for /f "delims=0123456789" %%x in ("%VICTORY_MENU_FPS%") do exit /b 0
set /a "menu_fps_num=%VICTORY_MENU_FPS%" 2>nul
if %menu_fps_num% LSS 1 exit /b 0
if %menu_fps_num% GTR 1000 exit /b 0
set /a "menu_fps_us=(1000000 + menu_fps_num / 2) / menu_fps_num"
if "%menu_fps_num%"=="60" (
  set "VICTORY_FRAME_INTERVAL_MS=16.667"
) else (
  set "VICTORY_FRAME_INTERVAL_MS="
)
set "VICTORY_FRAME_INTERVAL_US=%menu_fps_us%"
exit /b 0

:apply_menu_upscale
set "menu_sr=%VICTORY_MENU_SR%"
if not defined menu_sr (
  if "%VICTORY_XESS_SR%"=="1" (set "menu_sr=xess") else (set "menu_sr=dlss")
)
set "menu_dlss=%VICTORY_MENU_DLSS%"
if not defined menu_dlss (
  set "menu_dlss=performance"
  if defined VICTORY_DLSS_MODE set "menu_dlss=%VICTORY_DLSS_MODE%"
  if "%VICTORY_DLSS%"=="0" if not "%VICTORY_XESS_SR%"=="1" set "menu_dlss=off"
)
set "menu_fg=%VICTORY_MENU_FRAMEGEN%"
if not defined menu_fg (
  set "menu_fg=0"
  if "%VICTORY_FRAME_GEN%"=="1" set "menu_fg=2"
  if "%VICTORY_FRAMEGEN%"=="1" if defined VICTORY_FRAMEGEN_X set "menu_fg=%VICTORY_FRAMEGEN_X%"
  if "%VICTORY_XESS_FG%"=="1" (
    set "menu_fg=xess"
    if "%VICTORY_XESS_ADAPTIVE%"=="1" set "menu_fg=xess-adaptive"
  )
)
if "%menu_fg%"=="1" set "menu_fg=2"
set "menu_prebuilt="
if exist "%~dp0target\release\PREBUILT" set "menu_prebuilt=1"
set "menu_is_x="
if /i "%VICTORY_CONSOLE%"=="series-x" set "menu_is_x=1"
if /i "%VICTORY_CONSOLE%"=="ps5-pro" set "menu_is_x=1"
if /i "%menu_dlss%"=="off" (
  set "VICTORY_DLSS=0"
  set "VICTORY_XESS_SR=0"
  set "VICTORY_XESS_FG=0"
  set "VICTORY_XESS_ADAPTIVE=0"
  set "VICTORY_FRAMEGEN=0"
  set "VICTORY_FRAMEGEN_X="
  set "VICTORY_FRAME_GEN=0"
  set "VICTORY_FRAME_GEN_FRAMES="
  set "VICTORY_STREAMLINE_PRESENT=0"
  exit /b 0
)
set "VICTORY_DLSS_MODE=%menu_dlss%"
if /i "%menu_sr%"=="xess" (
  set "VICTORY_XESS_SR=1"
  set "VICTORY_DLSS=0"
) else (
  set "VICTORY_XESS_SR=0"
  if /i "%menu_fg%"=="xess" (
    set "VICTORY_DLSS=ngx"
  ) else if /i "%menu_fg%"=="xess-adaptive" (
    set "VICTORY_DLSS=ngx"
  ) else if defined menu_is_x (
    set "VICTORY_DLSS=1"
  ) else if defined menu_prebuilt (
    set "VICTORY_DLSS=1"
  ) else (
    set "VICTORY_DLSS=ngx"
  )
)
if /i "%menu_fg%"=="xess" (
  set "VICTORY_XESS_FG=1"
  set "VICTORY_XESS_ADAPTIVE=0"
  set "VICTORY_FRAMEGEN=0"
  set "VICTORY_FRAMEGEN_X="
  set "VICTORY_FRAME_GEN=0"
  set "VICTORY_FRAME_GEN_FRAMES="
  set "VICTORY_STREAMLINE_PRESENT=0"
  set "VICTORY_REFLEX=0"
  set "VICTORY_DLSS_RR=0"
) else if /i "%menu_fg%"=="xess-adaptive" (
  set "VICTORY_XESS_FG=1"
  set "VICTORY_XESS_ADAPTIVE=1"
  set "VICTORY_FRAMEGEN=0"
  set "VICTORY_FRAMEGEN_X="
  set "VICTORY_FRAME_GEN=0"
  set "VICTORY_FRAME_GEN_FRAMES="
  set "VICTORY_STREAMLINE_PRESENT=0"
  set "VICTORY_REFLEX=0"
  set "VICTORY_DLSS_RR=0"
) else if "%menu_fg%"=="0" (
  set "VICTORY_XESS_FG=0"
  set "VICTORY_XESS_ADAPTIVE=0"
  set "VICTORY_FRAMEGEN=0"
  set "VICTORY_FRAMEGEN_X="
  set "VICTORY_FRAME_GEN=0"
  set "VICTORY_FRAME_GEN_FRAMES="
  if "%VICTORY_DLSS%"=="1" set "VICTORY_STREAMLINE_PRESENT=1"
) else (
  set "VICTORY_XESS_FG=0"
  set "VICTORY_XESS_ADAPTIVE=0"
  if "%VICTORY_DLSS%"=="1" (
    set "VICTORY_FRAMEGEN=1"
    set "VICTORY_FRAMEGEN_X=%menu_fg%"
    set "VICTORY_FRAME_GEN=0"
    set "VICTORY_FRAME_GEN_FRAMES="
    set "VICTORY_TEXTURE_ROOM_PERCENT=80"
  ) else if /i "%VICTORY_DLSS%"=="ngx" (
    set "VICTORY_FRAMEGEN=0"
    set "VICTORY_FRAMEGEN_X="
    set "VICTORY_FRAME_GEN=1"
    set "VICTORY_FRAME_GEN_FRAMES=1"
    if "%menu_fg%"=="3" set "VICTORY_FRAME_GEN_FRAMES=2"
    if "%menu_fg%"=="4" set "VICTORY_FRAME_GEN_FRAMES=3"
    if "%menu_fg%"=="5" set "VICTORY_FRAME_GEN_FRAMES=4"
    if "%menu_fg%"=="6" set "VICTORY_FRAME_GEN_FRAMES=5"
    set "VICTORY_TEXTURE_ROOM_PERCENT=80"
  )
)
exit /b 0

:sync_menu_vars
set "VICTORY_MENU_CONSOLE=%VICTORY_CONSOLE%"
if /i "%VICTORY_DISPLAY_WIDE%"=="5120x1440" (
  set "VICTORY_MENU_RES=wide"
) else if /i "%VICTORY_DISPLAY_WIDE%"=="3440x1440" (
  set "VICTORY_MENU_RES=ultrawide"
) else if "%VICTORY_RENDER_1080P%"=="1" (
  set "VICTORY_MENU_RES=1080to1440"
) else if "%VICTORY_NATIVE_1440P%"=="1" (
  set "VICTORY_MENU_RES=1440"
) else if /i not "%VICTORY_CONSOLE%"=="series-s" (
  set "VICTORY_MENU_RES=4k"
) else if not defined VICTORY_MENU_RES (
  set "VICTORY_MENU_RES=1440"
)
if "%VICTORY_XESS_SR%"=="1" (
  set "VICTORY_MENU_SR=xess"
) else (
  set "VICTORY_MENU_SR=dlss"
)
if "%VICTORY_XESS_SR%"=="1" (
  set "VICTORY_MENU_DLSS=%VICTORY_DLSS_MODE%"
) else if "%VICTORY_DLSS%"=="0" (
  set "VICTORY_MENU_DLSS=off"
) else (
  set "VICTORY_MENU_DLSS=%VICTORY_DLSS_MODE%"
)
set "VICTORY_MENU_FRAMEGEN=0"
if "%VICTORY_FRAME_GEN%"=="1" (
  set "VICTORY_MENU_FRAMEGEN=2"
  if "%VICTORY_FRAME_GEN_FRAMES%"=="2" set "VICTORY_MENU_FRAMEGEN=3"
  if "%VICTORY_FRAME_GEN_FRAMES%"=="3" set "VICTORY_MENU_FRAMEGEN=4"
  if "%VICTORY_FRAME_GEN_FRAMES%"=="4" set "VICTORY_MENU_FRAMEGEN=5"
  if "%VICTORY_FRAME_GEN_FRAMES%"=="5" set "VICTORY_MENU_FRAMEGEN=6"
)
if "%VICTORY_FRAMEGEN%"=="1" if defined VICTORY_FRAMEGEN_X set "VICTORY_MENU_FRAMEGEN=%VICTORY_FRAMEGEN_X%"
if "%VICTORY_XESS_FG%"=="1" (
  set "VICTORY_MENU_FRAMEGEN=xess"
  if "%VICTORY_XESS_ADAPTIVE%"=="1" set "VICTORY_MENU_FRAMEGEN=xess-adaptive"
)
if not defined VICTORY_MENU_FPS (
  if "%VICTORY_FRAME_INTERVAL_MS%"=="33.333" (
    set "VICTORY_MENU_FPS=30"
  ) else if "%VICTORY_FRAME_INTERVAL_MS%"=="8.333" (
    set "VICTORY_MENU_FPS=120"
  ) else (
    set "VICTORY_MENU_FPS=60"
  )
)
exit /b 0
