@echo off
setlocal EnableExtensions DisableDelayedExpansion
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
if defined diag set "run_log=%VICTORY_DATA_DIR%\last-diag.log"
if "%VICTORY_PRELOAD_ONLY%"=="1" set "run_log=%VICTORY_DATA_DIR%\last-preload.log"
for %%i in ("%run_log%") do if not exist "%%~dpi." mkdir "%%~dpi."
> "%run_log%" echo VIctory launcher started. || exit /b 2
if "%VICTORY_LOG_WINDOW%"=="1" start "VIctory log" powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\tail-log.ps1" -Path "%run_log%"
set "VICTORY_LOG_FILE="
call :play >> "%run_log%" 2>&1
exit /b %errorlevel%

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
if not exist "%runner%" (
  echo No %runner%. Build it: cargo build --release --locked -p victory 1>&2
  echo   or, for diag: cargo build --locked --profile diag -p victory --features diagnostics 1>&2
  exit /b 2
)
rem VICTORY_TUDO=1: the set that is compiled and not run yet, on together (scripts\tudo.cmd; Play-VIctory-tudo.cmd sets it).
if "%VICTORY_TUDO%"=="1" call "%~dp0scripts\tudo.cmd"
rem The console the title sees: series-s (what is measured) or series-x. Launcher.cmd sets this and the rest of a player's choices.
if not defined VICTORY_CONSOLE set "VICTORY_CONSOLE=series-s"
rem The speed defaults, one file for this launcher and `victory play` (apps\victory\play-defaults.txt): what is set in the shell wins.
if not exist "%~dp0apps\victory\play-defaults.txt" (
  echo No %~dp0apps\victory\play-defaults.txt 1>&2
  exit /b 2
)
for /f "usebackq eol=# tokens=1* delims==" %%a in ("%~dp0apps\victory\play-defaults.txt") do if not defined %%a set "%%a=%%b"
if not defined VICTORY_CACHE_DIR if exist "%~dp0target\release\PREBUILT" set "VICTORY_CACHE_DIR=%LOCALAPPDATA%\victory\cache"
if not defined VICTORY_CACHE_DIR set "VICTORY_CACHE_DIR=D:\VIctory-data\cache-pareto"
rem Optional local override; the executable contains both compatibility inputs by default.
if not defined VICTORY_TITLE_DIR for %%d in ("%VICTORY_DATA_DIR%\title" "%VICTORY_GAME_DIR%\title" "%VICTORY_GAME_DIR%") do if not defined VICTORY_TITLE_DIR if exist "%%~d\title.toml" if not exist "%%~d\title.toml\" if exist "%%~d\bcpack-tables.bin" if not exist "%%~d\bcpack-tables.bin\" set "VICTORY_TITLE_DIR=%%~d"
if not defined VICTORY_TITLE_DIR set "VICTORY_TITLE_DIR=%VICTORY_DATA_DIR%\title"
if exist "%~dp0target\release\PREBUILT" (
  "%runner%" check-title "%VICTORY_TITLE_DIR%" "%game_exe%"
  if errorlevel 1 exit /b 2
)
rem The builder's memory switches only with the builder: with it off they cost the frame 7 ms (bis-bvhoff 40.0 ms against 47.0, RT off).
if "%VICTORY_BVH_BUILDER%"=="1" if not defined VICTORY_BVH_ONE_ARENA set "VICTORY_BVH_ONE_ARENA=1"
if "%VICTORY_BVH_BUILDER%"=="1" if not defined VICTORY_BVH_FAST_MEM set "VICTORY_BVH_FAST_MEM=1"
if "%VICTORY_BVH_BUILDER%"=="1" if not defined VICTORY_BVH_SIZES_SYNC set "VICTORY_BVH_SIZES_SYNC=1"
if "%VICTORY_BVH_BUILDER%"=="1" if not defined VICTORY_BVH_FAULTS_ALL set "VICTORY_BVH_FAULTS_ALL=16384"
rem NVIDIA DLSS serves the title's FSR upscaler, 960x540 up to 1920x1080, straight through NGX (needs scripts/dlss/fetch.sh before the build; VICTORY_DLSS=0: the title's FSR).
rem VICTORY_DLSS=1 is the Streamline path instead (sl.interposer.dll in VICTORY_STREAMLINE_DIR; without it DLSS stays off and the title's FSR runs, some 7 ms of the frame slower).
rem A release package (target\release\PREBUILT) has no NGX linked: DLSS goes through Streamline, loaded from NVIDIA's files at run time.
if not defined VICTORY_DLSS if exist "%~dp0target\release\PREBUILT" set "VICTORY_DLSS=1"
if not defined VICTORY_DLSS set "VICTORY_DLSS=ngx"
rem Streamline (frame generation, Reflex): the copy scripts/streamline/fetch.sh put in third_party.
if not defined VICTORY_STREAMLINE_DIR if exist "%~dp0third_party\streamline\bin\x64\sl.interposer.dll" set "VICTORY_STREAMLINE_DIR=%~dp0third_party\streamline\bin\x64"
rem Where Get-NVIDIA-DLSS.cmd / setup put NVIDIA's Streamline files (a source checkout's third_party copy wins).
if not defined VICTORY_STREAMLINE_DIR if exist "%~dp0nvidia-sdk\Streamline\bin\x64\sl.interposer.dll" set "VICTORY_STREAMLINE_DIR=%~dp0nvidia-sdk\Streamline\bin\x64"
rem where the time goes: lines only a diagnostics build prints
if defined diag if not defined VICTORY_REFRESH_SPLIT set "VICTORY_REFRESH_SPLIT=1"
if defined diag if not defined VICTORY_WAIT_SPLIT set "VICTORY_WAIT_SPLIT=1"
if defined diag if not defined VICTORY_DSTORAGE_STATS set "VICTORY_DSTORAGE_STATS=1"
if not defined VICTORY_DLSS_MODE set "VICTORY_DLSS_MODE=performance"
if defined diag if not defined VICTORY_LOG if not defined RUST_LOG set "VICTORY_LOG=info"
if not defined VICTORY_LOG if not defined RUST_LOG set "VICTORY_LOG=warn"
rem VICTORY_PRELOAD_ONLY=1: translate every shader and build the known pipelines with this start's
rem settings (they are part of the translations' key), then stop without starting the game.
rem capture.sh does it before a run whose exe or switches were not preloaded yet.
if "%VICTORY_PRELOAD_ONLY%"=="1" goto preload_only
rem A start whose translator, switches, driver or exe path were not preloaded yet preloads first, in this window, and
rem then starts the game (victory preload --if-needed; the key is in the cache's pipelines\preloaded.txt). A cold start
rem after a translator change made its pipelines while it loaded, and the title's own hang watchdog ended it 59 s in
rem (the deliberate write to 0). The preload's warnings go to last-preload-auto.log. VICTORY_PRELOAD_AUTO=0: never.
if not "%VICTORY_PRELOAD_AUTO%"=="0" (
  if not exist "%VICTORY_DATA_DIR%" mkdir "%VICTORY_DATA_DIR%"
  title VIctory - preload
  call "%runner%" preload --if-needed "%VICTORY_GAME_DIR%" 2> "%VICTORY_DATA_DIR%\last-preload-auto.log"
  if errorlevel 1 echo Preload stopped (code %errorlevel%; see %VICTORY_DATA_DIR%\last-preload-auto.log^); starting with what was cached.
  title VIctory
)
rem Memory is cleaned before the game starts (scripts\clean-memory.ps1: leftovers of this exe ended,
rem working sets trimmed, the modified list written, the low-priority standby purged; the last two need
rem an elevated shell). A run that started right after a preload paged hard (base-a-1128-1329, p95 60.5 ms).
rem VICTORY_CLEAN_MEMORY=0 leaves memory alone.
if not "%VICTORY_CLEAN_MEMORY%"=="0" powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\clean-memory.ps1" -Runner "%runner%"
"%runner%" run "%game_exe%" --console %VICTORY_CONSOLE% --execute
exit /b %errorlevel%

:preload_only
"%runner%" preload "%VICTORY_GAME_DIR%"
exit /b %errorlevel%
