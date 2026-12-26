# One-click measurement for the launcher's "Medir" switch: waits for the game, records its presents with
# PresentMon (the same collector and v2 metrics as scripts/capture/presentmon-window.ps1) until the game
# closes, then writes a short summary next to the CSV. The folder is what the player sends.
#
# This is not the qualified gate of docs/measuring.md (no capture lock, no window marker, no process
# identity check): it is for a player to measure a setting on their own PC. It needs administrator rights
# for the ETW session, asked once by the launcher before the game starts.
#
#   measure.ps1 -OutDir <folder>            wait for the game, record, summarise
#   measure.ps1 -Summarize <presentmon.csv> print the summary of an existing CSV
param(
    [string]$OutDir,
    [string]$Summarize,
    [string]$PresentMonPath,
    [int]$WaitSeconds = 900,
    # The menu, the loading and the first seconds of the world are not gameplay.
    [int]$SkipSeconds = 60,
    [string]$Settings,
    # Only a runner under this folder counts as the game (this checkout).
    [string]$GameRoot = (Split-Path $PSScriptRoot),
    # When the launcher asked for this recording (Unix seconds): a game created before it is not the one to record.
    [long]$SinceUnix = 0
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'trusted-path.ps1')
. (Join-Path $PSScriptRoot 'measure-timing.ps1')

# Nearest-rank percentile of a sorted array (no interpolation: a value that happened).
function Get-Percentile([double[]]$sorted, [double]$p) {
    if ($sorted.Count -eq 0) { return [double]::NaN }
    $rank = [math]::Ceiling($p / 100.0 * $sorted.Count)
    $sorted[[math]::Max(1, [int]$rank) - 1]
}

# Two series from the CSV: how long each frame stayed on screen (display) and the interval between the game's
# presents (present). PresentMon 2.x with --v2_metrics names them DisplayedTime and FrameTime; v1 names them
# MsBetweenDisplayChange and MsBetweenPresents (scripts/capture/display_diagnose.py reads the same pairs).
# Rows with NA or 0 are skipped. The clock of a row is its CPUStartDateTime (or TimeInDateTime), relative to the first row.
function Get-FrameSummary([string]$csv, [int]$skip) {
    $rows = @(Import-Csv -LiteralPath $csv)
    if ($rows.Count -eq 0) { throw "empty CSV: $csv" }
    $columns = $rows[0].PSObject.Properties.Name | ForEach-Object { $_.TrimStart([char]0xFEFF) }
    $pick = { param($names) $names | Where-Object { $columns -contains $_ } | Select-Object -First 1 }
    $display = & $pick 'DisplayedTime', 'MsBetweenDisplayChange'
    $present = & $pick 'FrameTime', 'MsBetweenPresents'
    $clock = & $pick 'CPUStartDateTime', 'TimeInDateTime'
    if (-not $display -and -not $present) { throw 'no DisplayedTime/MsBetweenDisplayChange or FrameTime/MsBetweenPresents column' }
    $inv = [Globalization.CultureInfo]::InvariantCulture
    $describe = {
        param($values)
        $sorted = [double[]]@($values | Sort-Object)
        $sum = ($sorted | Measure-Object -Sum).Sum
        [pscustomobject]@{
            frames = $sorted.Count
            p50 = Get-Percentile $sorted 50; p95 = Get-Percentile $sorted 95; p99 = Get-Percentile $sorted 99
            max = if ($sorted.Count) { $sorted[-1] } else { [double]::NaN }
            above50 = @($sorted | Where-Object { $_ -gt 50 }).Count
            fps = if ($sum -gt 0) { $sorted.Count / ($sum / 1000.0) } else { [double]::NaN }
        }
    }
    $series = [ordered]@{}
    foreach ($pair in @(@('display', $display), @('present', $present))) {
        if (-not $pair[1]) { continue }
        $column = $pair[1]
        $first = $null
        $all = [Collections.Generic.List[double]]::new()
        $kept = [Collections.Generic.List[double]]::new()
        foreach ($r in $rows) {
            $ms = 0.0
            if (-not [double]::TryParse([string]$r.$column, [Globalization.NumberStyles]::Float, $inv, [ref]$ms) -or $ms -le 0) { continue }
            $t = 0.0
            if ($clock) {
                $stamp = [datetime]::MinValue
                if ([datetime]::TryParse([string]$r.$clock, $inv, [Globalization.DateTimeStyles]::RoundtripKind, [ref]$stamp)) {
                    if ($null -eq $first) { $first = $stamp }
                    $t = ($stamp - $first).TotalSeconds
                }
            }
            $all.Add($ms)
            if ($t -ge $skip) { $kept.Add($ms) }
        }
        $series[$pair[0]] = [pscustomobject]@{ column = $column; whole = (& $describe $all); gameplay = (& $describe $kept) }
    }
    [pscustomobject]@{ rows = $rows.Count; series = $series; skip = $skip }
}

function Format-FrameSummary($s) {
    $inv = [Globalization.CultureInfo]::InvariantCulture
    $line = {
        param($name, $d)
        if ($d.frames -eq 0) { return "  $name`: no frames" }
        '  {0}: {1} frames, p50 {2} ms, p95 {3} ms, p99 {4} ms, max {5} ms, {6} above 50 ms, {7} presents a second on average' -f $name, $d.frames,
            $d.p50.ToString('0.00', $inv), $d.p95.ToString('0.00', $inv), $d.p99.ToString('0.00', $inv), $d.max.ToString('0.00', $inv), $d.above50, $d.fps.ToString('0.0', $inv)
    }
    $out = @("rows in the CSV: $($s.rows); percentiles are nearest rank, in milliseconds",
        'PresentMon counts every present. With frame generation on (2x or more) the generated frames are among them: these are then not the game''s frames, and its frame rate is the FPS figure of its own line and log.')
    foreach ($name in $s.series.Keys) {
        $one = $s.series[$name]
        $out += "$name ($($one.column))"
        $out += (& $line 'whole run' $one.whole)
        $out += (& $line "after the first $($s.skip) s" $one.gameplay)
    }
    $out -join [Environment]::NewLine
}

if ($Summarize) {
    Format-FrameSummary (Get-FrameSummary $Summarize $SkipSeconds)
    return
}
if (-not $OutDir) { throw 'give -OutDir or -Summarize' }

# The results go to a folder that only administrators can change (everyone may read it), directly under ProgramData:
# this process runs elevated and must not write where an ordinary user could plant a link. The caller names it.
$common = [Environment]::GetFolderPath('CommonApplicationData')
try {
    if ([IO.Path]::GetFullPath((Split-Path -Parent ([IO.Path]::GetFullPath($OutDir)))).TrimEnd('\') -ne [IO.Path]::GetFullPath($common).TrimEnd('\') -or (Split-Path -Leaf $OutDir) -notlike 'VIctoryMeasure-*') {
        throw "-OutDir must be a new VIctoryMeasure-* folder directly under $common"
    }
    $OutDir = [IO.Path]::GetFullPath($OutDir)
    New-AdminOnlyFolder $OutDir @('S-1-5-32-545')
    $owned = Test-AdminOwned $OutDir
    if ($owned) { throw $owned }
} catch {
    # Say why where the launcher looks, when that place can be trusted (see Write-RefusalNote).
    Write-RefusalNote $OutDir "OUTDIR_NOT_SAFE: $($_.Exception.Message)"
    throw "OUTDIR_NOT_SAFE: $($_.Exception.Message)"
}
$status = Join-Path $OutDir 'measure-status.txt'
function Note([string]$text) { "$(Get-Date -Format o) $text" | Add-Content -LiteralPath $status }
$pinned = $null; $source = $null; $safeFolder = $null
try {
    if (-not $PresentMonPath) { throw 'PresentMon not found: give -PresentMonPath' }
    # PresentMon runs with our administrator rights, so it must be a file that an ordinary user cannot rewrite, and the
    # file that runs must be the file that was checked. The candidate is opened with no sharing for writing or deleting
    # and checked while open (Test-TrustedExecutable: owner, permissions of it and of every folder above it, no links);
    # its bytes are then copied into a new folder that only administrators can use, and that copy is checked the same
    # way and run. Nothing between the check and the run can be swapped: the original is held open, the copy lives
    # where an ordinary user cannot write.
    # -PresentMonPath may list several candidates, separated by a bar, in order of preference: the first that is safe wins.
    $refused = $null
    foreach ($candidate in @($PresentMonPath -split '\|' | Where-Object { $_ })) {
        $full = [IO.Path]::GetFullPath($candidate)
        if (-not (Test-Path -LiteralPath $full -PathType Leaf)) { continue }
        $handle = [IO.File]::Open($full, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
        $unsafe = Test-TrustedExecutable $full
        if ($unsafe) { $handle.Dispose(); if (-not $refused) { $refused = $unsafe }; continue }
        $source = $handle; $PresentMonPath = $full; break
    }
    if (-not $source) { throw "UNTRUSTED_PRESENTMON: $(if ($refused) { $refused } else { 'no PresentMon found' }). Put PresentMon in C:\Program Files\PresentMon." }
    $admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    if (-not $admin) { throw 'NOT_ELEVATED: PresentMon needs administrator rights for its ETW session' }
    $safeFolder = Join-Path $OutDir 'bin'
    [void][IO.Directory]::CreateDirectory($safeFolder)
    $pinned = Copy-Pinned $source (Join-Path $safeFolder (Split-Path -Leaf $PresentMonPath))
    $source.Dispose()
    $runPath = $pinned.Name
    $unsafe = Test-TrustedExecutable $runPath
    if ($unsafe) { throw "UNTRUSTED_PRESENTMON: the copy $unsafe" }
    Note 'waiting for the game'
    # The game is this checkout's runner started with "run ... --execute" after the launcher asked for this recording
    # (-SinceUnix; the answer to Windows' question may take a while): not the preload, the launcher, another
    # checkout's runner or a game that was already running.
    $started = Get-Date
    # Both sides in UTC: -SinceUnix is UTC seconds, and Win32_Process.CreationDate is a local-time DateTime. No margin: the
    # launcher's seconds are cut down, so they are never later than the request, and the game starts after the request.
    $since = if ($SinceUnix -gt 0) { [DateTimeOffset]::FromUnixTimeSeconds($SinceUnix).UtcDateTime } else { $started.ToUniversalTime() }
    $limit = $started.AddSeconds($WaitSeconds)
    $names = 'victory.exe', 'victory-3d-rtx-pareto-residency.exe'
    $under = [IO.Path]::GetFullPath($GameRoot).TrimEnd('\') + '\'
    $game = $null
    while (-not $game) {
        $game = Get-CimInstance Win32_Process | Where-Object {
            $names -contains $_.Name -and $_.CommandLine -match '\srun\s' -and $_.CommandLine -match '--execute' -and
            $_.ExecutablePath -and ([IO.Path]::GetFullPath($_.ExecutablePath)).StartsWith($under, [StringComparison]::OrdinalIgnoreCase) -and
            $_.CreationDate.ToUniversalTime() -ge $since
        } | Select-Object -First 1
        if ($game) { break }
        if ((Get-Date) -ge $limit) { throw "TIMEOUT: the game did not start within $WaitSeconds s" }
        Start-Sleep -Milliseconds 500
    }
    $csv = Join-Path $OutDir 'presentmon-v2.csv'
    if (Test-Path -LiteralPath $csv) { throw 'CSV already exists; refusing to overwrite' }
    # The game may have opened before Windows' administrator question was answered: say so, and count the seconds to
    # skip from the game's start (measure-timing.ps1).
    $late = Get-LateSeconds $game.CreationDate.ToUniversalTime() (Get-Date).ToUniversalTime()
    $skip = Get-EffectiveSkip $SkipSeconds $late
    Note ("game pid $($game.ProcessId), $($game.Name); recording began {0:0} s after the game started; skipping {1} s of the CSV" -f $late, $skip)
    if ($Settings) {
        try {
            Copy-SafeSettings $Settings (Join-Path $OutDir 'panel.json')
        } catch {
            Note "warning: settings not copied: $($_.Exception.Message)"
        }
    }
    # A session of our own, never --stop_existing_session: it would end someone else's trace.
    $arguments = @('--process_id', "$($game.ProcessId)", '--v2_metrics', '--write_display_metadata', '--date_time',
        '--output_file', ('"' + $csv + '"'), '--no_console_stats', '--session_name', "VIctoryMeasure-$($game.ProcessId)", '--terminate_on_proc_exit')
    $proc = Start-Process -FilePath $runPath -ArgumentList $arguments -PassThru -Wait -NoNewWindow -RedirectStandardOutput (Join-Path $OutDir 'presentmon-stdout.txt') -RedirectStandardError (Join-Path $OutDir 'presentmon-stderr.txt')
    Note "PresentMon exit code $($proc.ExitCode)"
    if ($proc.ExitCode -ne 0) { throw "PRESENTMON_FAILED: exit $($proc.ExitCode); see presentmon-stderr.txt" }
    if (-not (Test-Path -LiteralPath $csv -PathType Leaf)) { throw 'NO_CSV: PresentMon saw no presents of the game' }
    $summary = ("recording began {0:0} s after the game started; the gameplay figures leave out the first {1} s of the game" -f $late, $SkipSeconds) + [Environment]::NewLine + (Format-FrameSummary (Get-FrameSummary $csv $skip))
    $summary | Set-Content -LiteralPath (Join-Path $OutDir 'summary.txt') -Encoding UTF8
    Note 'done'
    Note $summary
    Start-Process explorer.exe -ArgumentList ('"' + $OutDir + '"')
} catch {
    Note "FAILED: $($_.Exception.Message)"
    Write-Error $_.Exception.Message
    exit 1
} finally {
    if ($source) { $source.Dispose() }
    if ($pinned) { $pinned.Dispose() }
    if ($safeFolder) { Remove-Item -LiteralPath $safeFolder -Recurse -Force -ErrorAction SilentlyContinue }
}
