# Run separately from an already elevated terminal before the measured window.
# Does not elevate, launch a game, touch capture.lock, or stop existing ETW.
param(
    [Parameter(Mandatory = $true)][string] $CaptureDir,
    [string] $PresentMonPath = 'D:\VIctory-data\tools\presentmon\PresentMon-2.6.0-x64.exe',
    [ValidateSet('V2', 'FrameViewV1', 'ApiOnly')][string] $Collector = 'V2',
    [string] $FrameViewPath = 'C:\Program Files\NVIDIA Corporation\FrameViewSDK\bin\PresentMon_x64.exe',
    [ValidateRange(1, 3600)][int] $WaitSeconds = 900
)
$ErrorActionPreference = 'Stop'
# Header and first data row of a display-change CSV. PresentMon 2.x with
# --v2_metrics names the display interval DisplayedTime (v1: MsBetweenDisplayChange);
# the file also starts with a UTF-8 BOM, which is stripped here in case the
# reader keeps it. A header with no data row is not a measurement.
function Test-DisplayCsvHead([string[]] $Lines) {
    if ($null -eq $Lines -or $Lines.Count -lt 2) { return $false }
    $head = $Lines[0].TrimStart([char]0xFEFF)
    if ([string]::IsNullOrWhiteSpace($Lines[1])) { return $false }
    $columns = $head.Split(',')
    if ($columns -notcontains 'PresentMode' -or $columns -notcontains 'ProcessID') { return $false }
    return ($columns -contains 'MsBetweenDisplayChange') -or ($columns -contains 'DisplayedTime')
}
$status = $null
$ownsStatus = $false
$started = $false
try {
    # The named capture folder may be created AFTER this elevated helper has
    # armed itself. Never create it here: capture.sh owns the directory.
    $capture = [IO.Path]::GetFullPath($CaptureDir)
    $limit = (Get-Date).AddSeconds($WaitSeconds)
    while (-not (Test-Path -LiteralPath $capture -PathType Container)) {
        if ((Get-Date) -ge $limit) { throw "TIMEOUT: capture folder not created: $capture" }
        Start-Sleep -Milliseconds 300
    }
    $status = Join-Path $capture 'presentmon-status.txt'
    # CreateNew is atomic: two prearmed helpers cannot both own this capture.
    # Keep the file as our ownership marker; later status writes append to it.
    try {
        $statusStream = [IO.File]::Open($status, [IO.FileMode]::CreateNew,
            [IO.FileAccess]::Write, [IO.FileShare]::Read)
    } catch [IO.IOException] {
        throw 'STATUS_ALREADY_CLAIMED: presentmon-status.txt exists or could not be exclusively created'
    }
    $ownsStatus = $true
    try {
        $statusWriter = [IO.StreamWriter]::new($statusStream)
        try { $statusWriter.WriteLine("state=WAITING; at=$(Get-Date -Format o)") }
        finally { $statusWriter.Dispose() }
    } finally { $statusStream.Dispose() }
    # FrameView ships a separate PresentMon collector implementation. It has
    # v1 metrics only; its display-change rows must pass the same validation.
    $collectorPath = if ($Collector -eq 'FrameViewV1') { $FrameViewPath } else { $PresentMonPath }
    if (-not (Test-Path -LiteralPath $collectorPath -PathType Leaf)) { throw "PresentMon collector executable missing: $collectorPath" }
    $admin = ([Security.Principal.WindowsPrincipal] [Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
        [Security.Principal.WindowsBuiltInRole]::Administrator)
    if (-not $admin) { throw 'NOT_ELEVATED: use gsudo BEFORE the window, not during measurement' }
    $windowFile = Join-Path $capture 'window'
    $pidFile = Join-Path $capture 'game.pid'
    $t0File = Join-Path $capture 't0'
    while (-not ((Test-Path -LiteralPath $windowFile) -and
                  (Test-Path -LiteralPath $pidFile) -and
                  (Test-Path -LiteralPath $t0File))) {
        if ((Get-Date) -ge $limit) { throw 'TIMEOUT: no game.pid/t0/window before deadline' }
        Start-Sleep -Milliseconds 300
    }
    # Shell redirection creates game.pid and t0 before it writes the bytes.
    # Retry incomplete identifiers, including transient empty files, but do
    # not accept malformed or out-of-range values after the existing deadline.
    do {
        $idText = ([string](Get-Content -LiteralPath $pidFile -Raw -ErrorAction SilentlyContinue)).Trim()
        $t0Text = ([string](Get-Content -LiteralPath $t0File -Raw -ErrorAction SilentlyContinue)).Trim()
        $parsedPid = 0
        $parsedT0 = [long]0
        if ($idText -match '^[0-9]+$' -and $t0Text -match '^[0-9]+$' -and
            [int]::TryParse($idText, [ref]$parsedPid) -and
            [long]::TryParse($t0Text, [ref]$parsedT0) -and
            $parsedPid -gt 0 -and $parsedT0 -gt 0) { break }
        if ((Get-Date) -ge $limit) { throw 'TIMEOUT_BAD_IDENTIFIERS: game.pid/t0 incomplete, malformed or out of range' }
        Start-Sleep -Milliseconds 100
    } while ($true)
    $gameId = $parsedPid
    $t0 = $parsedT0
    # The marker is written through shell redirection, so it can briefly be
    # empty after its file appears. Wait for both complete timestamps.
    do {
        $windowText = (Get-Content -LiteralPath $windowFile -Raw -ErrorAction SilentlyContinue)
        $period = (([string]$windowText).Trim() -split '\s+')
        if ($period.Count -eq 2 -and $period[0] -match '^[0-9]+$' -and $period[1] -match '^[0-9]+$') { break }
        if ((Get-Date) -ge $limit) { throw 'TIMEOUT: window marker incomplete' }
        Start-Sleep -Milliseconds 100
    } while ($true)
    $startUnix = [long]$period[0]
    $endUnix = [long]$period[1]
    $nowUnix = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
    if ($startUnix -lt $t0 -or $endUnix -le $startUnix -or $nowUnix -gt $endUnix) {
        throw "INVALID_WINDOW: t0=$t0 start=$startUnix end=$endUnix now=$nowUnix"
    }
    $game = Get-Process -Id $gameId -ErrorAction Stop
    $actual = [IO.Path]::GetFullPath($game.Path)
    $runner = [IO.Path]::GetFullPath((Join-Path (Split-Path $capture -Parent) 'runner\victory.exe'))
    $fresh = [IO.Path]::GetFullPath((Join-Path $capture 'victory.exe'))
    if (-not ($actual -ieq $runner -or $actual -ieq $fresh)) {
        throw "WRONG_PROCESS: PID $gameId path=$actual is not this capture's runner"
    }
    $startedUnix = [DateTimeOffset]::new($game.StartTime.ToUniversalTime()).ToUnixTimeSeconds()
    if ($startedUnix -lt ($t0 - 2) -or $startedUnix -gt $endUnix) {
        throw "REUSED_PID_OR_WRONG_START: process started at $startedUnix; capture t0=$t0"
    }
    $csvName = if ($Collector -eq 'FrameViewV1') { 'presentmon-frameview-v1.csv' }
        elseif ($Collector -eq 'ApiOnly') { 'presentmon-api-only.csv' }
        else { 'presentmon-v2.csv' }
    $csv = Join-Path $capture $csvName
    if (Test-Path -LiteralPath $csv) { throw 'CSV already exists; refusing overwrite' }
    $remaining = [math]::Max(1, [math]::Ceiling($endUnix - [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()))
    $session = "VIctoryCapture-$gameId-$t0"
    $startQpc = [Diagnostics.Stopwatch]::GetTimestamp()
    $qpcHz = [Diagnostics.Stopwatch]::Frequency
    $startAnchor = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
    @(
        'state=RUNNING'
        "game_pid=$gameId"
        "game_started_unix=$startedUnix"
        "capture_t0=$t0"
        "window_start_unix=$startUnix"
        "window_end_unix=$endUnix"
        "start_observed_unix=$([DateTimeOffset]::UtcNow.ToUnixTimeSeconds())"
        "session_name=$session"
        'session_isolated=true'
        "collector=$Collector"
        "collector_executable=$collectorPath"
        "qpc_frequency_hz=$qpcHz"
        "qpc_start_ticks=$startQpc"
        "qpc_start_unix_ms=$startAnchor"
    ) | Add-Content -LiteralPath $status
    $out = Join-Path $capture 'presentmon-stdout.txt'
    $err = Join-Path $capture 'presentmon-stderr.txt'
    # Unique ETW session, no --stop_existing_session; never touch WPR.
    # API-only is intentionally not a display measurement. Windows versions
    # with unavailable display ETW may still publish CPU/DXGI Present events.
    $formatArgs = if ($Collector -eq 'FrameViewV1') { @('--v1_metrics') }
        elseif ($Collector -eq 'ApiOnly') { @('--v2_metrics', '--no_track_display', '--no_track_gpu') }
        else { @('--v2_metrics', '--write_display_metadata') }
    $arguments = @('--process_id', "$gameId") + $formatArgs + @('--date_time',
        '--output_file', ('"' + $csv + '"'), '--no_console_stats',
        '--session_name', $session, '--timed', "$remaining", '--terminate_after_timed')
    $started = $true
    $proc = Start-Process -FilePath $collectorPath -ArgumentList $arguments -PassThru -Wait -NoNewWindow -RedirectStandardOutput $out -RedirectStandardError $err
    $stopQpc = [Diagnostics.Stopwatch]::GetTimestamp()
    $stopAnchor = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
    "exit_code=$($proc.ExitCode)" | Add-Content -LiteralPath $status
    "qpc_stop_ticks=$stopQpc" | Add-Content -LiteralPath $status
    "qpc_stop_unix_ms=$stopAnchor" | Add-Content -LiteralPath $status
    "collector_wall_elapsed_ms=$([math]::Round(1000.0 * ($stopQpc - $startQpc) / $qpcHz, 2))" | Add-Content -LiteralPath $status
    if ($proc.ExitCode -ne 0) { throw "PRESENTMON_FAILED: exit=$($proc.ExitCode); check stderr including access-denied" }
    if (-not (Test-Path -LiteralPath $csv -PathType Leaf)) { throw 'NO_CSV: collector returned success but supplied no matched present events; no metric can be claimed' }
    $lines = @(Get-Content -LiteralPath $csv -TotalCount 2)
    $validation = Join-Path $capture "presentmon-$Collector-validation.json"
    $validationOut = Join-Path $capture "presentmon-$Collector-validation.txt"
    $python = (Get-Command python -ErrorAction Stop).Source
    if ($Collector -eq 'ApiOnly') {
        if ($lines.Count -lt 2 -or $lines[0] -notmatch 'CPUStartDateTime' -or $lines[0] -notmatch 'FrameTime' -or $lines[0] -notmatch 'ProcessID' -or $lines[0] -match 'MsBetweenDisplayChange') {
            throw 'INVALID_API_SCHEMA: expected API-only CPUStartDateTime/FrameTime rows without display columns'
        }
        $apiAnalyzer = Join-Path $PSScriptRoot 'presentmon_api_diagnose.py'
        & $python -B -I $apiAnalyzer $csv --pid $gameId --window-file $windowFile --collector-start-unix-ms $startAnchor --collector-stop-unix-ms $stopAnchor --json $validation *> $validationOut
        if ($LASTEXITCODE -ne 0) { throw "INVALID_API_STREAM: inspect $validationOut" }
        $checked = Get-Content -LiteralPath $validation -Raw | ConvertFrom-Json
        if ($null -ne $checked.qualified_display_p99_ms) { throw 'API_ONLY_DISPLAY_MISLABEL: display qualification is forbidden' }
        "state=COMPLETE_API_ONLY; csv=$csv; api_rows=$($checked.rows); window_coverage=$($checked.window_time_coverage); clock_shift_seconds=$($checked.collector_clock_shift_seconds); displayed_p95_p99=UNMEASURED" | Add-Content -LiteralPath $status
        Write-Output "COMPLETE_API_ONLY (display UNMEASURED): $csv"
        return
    }
    if (-not (Test-DisplayCsvHead $lines)) {
        throw 'PARTIAL_CSV: no valid header and data row; trace is not a valid measurement'
    }
    # Validate the full selected stream, PID, time window and display-change
    # coverage before claiming the collector succeeded. A header and one row
    # cannot establish any displayed-frame distribution.
    $analyzer = Join-Path $PSScriptRoot 'display_diagnose.py'
    & $python -B -I $analyzer $csv --pid $gameId --window-file $windowFile --collector-start-unix-ms $startAnchor --collector-stop-unix-ms $stopAnchor --json $validation *> $validationOut
    if ($LASTEXITCODE -ne 0) { throw "INVALID_PRESENT_STREAM: collector output failed PID/window/stream validation; see $validationOut" }
    $checked = Get-Content -LiteralPath $validation -Raw | ConvertFrom-Json
    if ($checked.display_change_intervals.count -lt 100 -or $checked.display_change_coverage -lt 0.95) {
        throw 'INSUFFICIENT_DISPLAY_EVENTS: fewer than 100 display changes or below 95 percent coverage'
    }
    if ($checked.selection.capture_window_coverage -lt 0.90) {
        throw "INCOMPLETE_WINDOW: collector covers only $($checked.selection.capture_window_coverage) of requested time"
    }
    $qualified = if ($null -eq $checked.qualified_display_p99_ms) { 'UNVERIFIED' } else { "$($checked.qualified_display_p99_ms)" }
    "state=COMPLETE; csv=$csv; display_events=$($checked.display_change_intervals.count); display_coverage=$($checked.display_change_coverage); window_coverage=$($checked.selection.capture_window_coverage); qualified_display_p99_ms=$qualified" | Add-Content -LiteralPath $status
    Write-Output "COMPLETE: $csv"
} catch {
    $msg = $_.Exception.Message
    if ($ownsStatus) { "state=FAILED; started=$started; reason=$msg" | Add-Content -LiteralPath $status }
    Write-Error $msg
    exit 1
}
