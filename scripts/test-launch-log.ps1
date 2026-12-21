# Runs the batch launcher in a disposable tree without a game or a build.
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
$tmp = Join-Path ([IO.Path]::GetTempPath()) ('victory-log-test-' + [guid]::NewGuid())
[void](New-Item -ItemType Directory -Path $tmp)
try {
    $failed = @()

    Copy-Item (Join-Path $root 'Play-VIctory.cmd') $tmp
    [void](New-Item -ItemType Directory -Path "$tmp\apps\victory", "$tmp\fixture\title")
    [IO.File]::WriteAllText("$tmp\apps\victory\play-defaults.txt", '# no game settings needed')
    [IO.File]::WriteAllText("$tmp\fixture\title\bcpack-tables.bin", '')
    [IO.File]::WriteAllText("$tmp\fixture\title\title.toml", '')
    # FINDSTR is an existing executable: it prints the matching fixture and reports a missing --console file.
    $lines = @('@echo off', 'setlocal EnableExtensions DisableDelayedExpansion')
    foreach ($name in @('VICTORY_GAME_DIR', 'VICTORY_DATA_DIR', 'VICTORY_TITLE_DIR', 'VICTORY_RUNNER', 'VICTORY_LOG_FILE', 'VICTORY_LOG_WINDOW', 'VICTORY_TUDO', 'VICTORY_PRELOAD_ONLY', 'VICTORY_PRELOAD', 'VICTORY_MENU_FILE', 'VICTORY_MENU_PLAY', 'VICTORY_MENU_ARGS')) {
        $lines += 'set "' + $name + '="'
    }
    $lines += @('set "VICTORY_GAME_DIR=%~dp0fixture"', 'set "VICTORY_DATA_DIR=%~dp0fixture"', 'set "VICTORY_MENU_FILE=%~dp0fixture\victory-settings.txt"', 'set "VICTORY_RUNNER=%SystemRoot%\System32\findstr.exe"', 'set "VICTORY_PRELOAD_AUTO=0"', 'set "VICTORY_CLEAN_MEMORY=0"', 'set "VICTORY_LOG_WINDOW=0"', 'if not "%~1"=="" set "VICTORY_LOG_FILE=%~dp0nested logs\last-run.log"', 'if "%~1"=="separate-data" set "VICTORY_DATA_DIR=%~dp0other data"', 'if "%~1"=="explicit-missing" set "VICTORY_TITLE_DIR=%~dp0missing"', 'call "%~dp0Play-VIctory.cmd"', 'exit /b %errorlevel%')
    [IO.File]::WriteAllLines("$tmp\test.cmd", [string[]]$lines)
    function Invoke-Fixture([string]$arguments) {
        $start = New-Object System.Diagnostics.ProcessStartInfo
        $start.FileName = $env:ComSpec
        $start.Arguments = '/d /c ""' + "$tmp\test.cmd" + '" ' + $arguments + '"'
        $start.WorkingDirectory = $tmp
        $start.UseShellExecute = $false
        $start.CreateNoWindow = $true
        $process = [System.Diagnostics.Process]::Start($start)
        try { $process.WaitForExit(); return $process.ExitCode } finally { $process.Dispose() }
    }

    $log = "$tmp\fixture\last-play.log"
    $rc = Invoke-Fixture ''
    if ($rc -ne 2) { $failed += "preflight rc=$rc (expected 2)" }
    if (-not (Test-Path -LiteralPath $log) -or -not (Select-String -LiteralPath $log -SimpleMatch 'Set VICTORY_GAME_DIR' -Quiet)) {
        $failed += 'missing preflight error in default log'
    }
    $fixture = "$tmp\fixture\game_scarlett_master.exe"
    [IO.File]::WriteAllText($fixture, "run fixture-stdout`r`n")
    foreach ($run in @(@{ args = ''; log = $log }, @{ args = 'override'; log = "$tmp\nested logs\last-run.log" })) {
        $rc = Invoke-Fixture $run.args
        if ($rc -ne 0) { $failed += "runner rc=$rc (expected 0)" }
        foreach ($text in 'fixture-stdout', '--console') {
            if (-not (Test-Path -LiteralPath $run.log) -or -not (Select-String -LiteralPath $run.log -SimpleMatch $text -Quiet)) {
                $failed += "missing $text in $($run.log)"
            }
        }
    }
    $rc = Invoke-Fixture 'separate-data'
    if ($rc -ne 0) { $failed += "auto-detect game/title rc=$rc (expected 0)" }
    Move-Item -LiteralPath "$tmp\fixture\title\title.toml" -Destination "$tmp\fixture\title.toml"
    $rc = Invoke-Fixture 'separate-data'
    if ($rc -ne 0) { $failed += "partial override falls back to embedded inputs rc=$rc (expected 0)" }
    Move-Item -LiteralPath "$tmp\fixture\title\bcpack-tables.bin" -Destination "$tmp\fixture\bcpack-tables.bin"
    $rc = Invoke-Fixture 'separate-data'
    if ($rc -ne 0) { $failed += "auto-detect game root rc=$rc (expected 0)" }
    $rc = Invoke-Fixture 'explicit-missing'
    if ($rc -ne 0) { $failed += "missing optional folder rc=$rc (expected 0)" }
    Move-Item -LiteralPath "$tmp\fixture\title.toml" -Destination "$tmp\fixture\title\title.toml"
    Move-Item -LiteralPath "$tmp\fixture\bcpack-tables.bin" -Destination "$tmp\fixture\title\bcpack-tables.bin"
    Move-Item -LiteralPath "$tmp\fixture\title" -Destination "$tmp\saved title"
    $rc = Invoke-Fixture 'separate-data'
    if ($rc -ne 0) { $failed += "no external title data rc=$rc (expected 0)" }
    Move-Item -LiteralPath "$tmp\saved title" -Destination "$tmp\fixture\title"
    [IO.File]::WriteAllText($fixture, '')
    $rc = Invoke-Fixture ''
    if ($rc -ne 1) { $failed += "nonmatching runner rc=$rc (expected 1)" }
    # The setup and panel must resolve the same folders as the batch launcher.
    $foldersScript = Join-Path $root 'scripts\folders.ps1'
    $root = $tmp
    $pt = $false
    function T([string]$p, [string]$e) { $e }
    $env:VICTORY_TITLE_DIR = ''
    $env:VICTORY_GAME_DIR = "$tmp\fixture"
    $env:VICTORY_DATA_DIR = "$tmp\other data"
    . $foldersScript
    $title = $script:Folders | Where-Object { $_.kind -eq 'title' }
    if ((Folder-Value $title) -ne "$tmp\fixture\title") { $failed += 'panel did not detect game/title' }
    [void](New-Item -ItemType Directory -Path "$tmp\other data\title")
    [IO.File]::WriteAllText("$tmp\other data\title\title.toml", '')
    [IO.File]::WriteAllText("$tmp\other data\title\bcpack-tables.bin", '')
    if ((Folder-Value $title) -ne "$tmp\other data\title") { $failed += 'panel did not prefer data/title' }
    $env:VICTORY_TITLE_DIR = "$tmp\missing"
    if ((Folder-Value $title) -ne "$tmp\missing" -or -not (Folder-Check $title (Folder-Value $title)).ok) { $failed += 'panel did not accept missing optional path' }
    if ($failed) { throw ($failed -join '; ') }
    'Launcher logging regression passed'
} finally { Remove-Item -LiteralPath $tmp -Recurse -Force }
