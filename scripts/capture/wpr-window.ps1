# Arm from an already elevated PowerShell terminal before the game's window.
# This helper never starts the game, modifies capture.sh or cancels WPR.
# Example:
# powershell -NoProfile -ExecutionPolicy Bypass -File scripts/capture/wpr-window.ps1 -CaptureDir D:\VIctory-data\profile\run-1206-1200
param(
    [string] $CaptureDir,
    [ValidateSet('Cpu', 'CpuGpu')][string] $Mode = 'CpuGpu',
    [ValidateRange(5, 30)][int] $TraceSeconds = 15,
    [ValidateRange(15, 300)][int] $ExpectedWindowSeconds = 60,
    [ValidateRange(30, 1800)][int] $WaitSeconds = 900,
    [switch] $SelfTest
)

$ErrorActionPreference = 'Stop'

function UnixMs {
    return [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
}

function Read-WindowText([string] $content) {
    $parts = @($content.Trim() -split '\s+')
    if ($parts.Count -ne 2 -or $parts[0] -notmatch '^[0-9]+$' -or $parts[1] -notmatch '^[0-9]+$') {
        throw 'INVALID_WINDOW_FORMAT: expected two Unix seconds'
    }
    $start = [long]::Parse($parts[0], [Globalization.CultureInfo]::InvariantCulture)
    $end = [long]::Parse($parts[1], [Globalization.CultureInfo]::InvariantCulture)
    if ($start -le 0 -or $end -le $start) { throw 'INVALID_WINDOW_RANGE' }
    return @($start, $end)
}

function Is-WprIdle([string] $status) {
    # Fail closed on unexpected versions/localizations.
    return $status.Trim() -cmatch '(?m)^WPR is not recording\s*$'
}

function Test-WindowBounds([long] $start, [long] $end, [long] $t0, [long] $now) {
    if ($t0 -le 0 -or $start -lt $t0 -or $end -le $start) { throw 'INVALID_WINDOW_BOUNDS' }
    if ($end - $start -ne $ExpectedWindowSeconds) { throw 'WRONG_WINDOW_LENGTH' }
    if ($now -ge $end) { throw 'WINDOW_ALREADY_ENDED' }
    return ($end - $TraceSeconds) * 1000L
}

if ($SelfTest) {
    $sample = Read-WindowText '1700000000 1700000060'
    if ($sample.Count -ne 2 -or $sample[1] -ne 1700000060) { throw 'SelfTest window parse failed' }
    if ((Test-WindowBounds $sample[0] $sample[1] 1699999999 1700000001) -ne 1700000045000) {
        throw 'SelfTest trigger timestamp failed'
    }
    if (-not (Is-WprIdle "WPR is not recording`r`n")) { throw 'SelfTest idle check failed' }
    if (Is-WprIdle 'WPR is recording') { throw 'SelfTest active session check failed' }
    $invalid = $false
    try { $null = Read-WindowText '1700000000' } catch { $invalid = $true }
    if (-not $invalid) { throw 'SelfTest malformed window accepted' }
    $invalid = $false
    try { $null = Test-WindowBounds 1700000000 1700000060 1700000100 1700000001 } catch { $invalid = $true }
    if (-not $invalid) { throw 'SelfTest inconsistent t0 accepted' }
    Write-Output 'wpr-window: pure self-test passed'
    return
}

if ([string]::IsNullOrWhiteSpace($CaptureDir)) { throw 'CaptureDir is required' }
$admin = ([Security.Principal.WindowsPrincipal] [Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
    [Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $admin) { throw 'NOT_ELEVATED: run from a terminal elevated before the measured window' }

$capture = [IO.Path]::GetFullPath($CaptureDir)
$profile = Join-Path $PSScriptRoot 'cpu-hardfault.wprp'
if (-not (Test-Path -LiteralPath $profile -PathType Leaf)) { throw 'WPR profile missing' }
$deadline = (Get-Date).AddSeconds($WaitSeconds)
$statusFile = $null
$ownsTrace = $false
$wprStarted = $false
$problem = $null
$gameId = 0
$endUnix = 0L
$startStatus = ''
$stopStatus = ''
$etl = Join-Path $capture 'cpu-hardfault.etl'

function Add-Status([string] $message) {
    if ($statusFile) { [IO.File]::AppendAllText($statusFile, "$message`r`n") }
}

function Stamp([string] $stage) {
    Add-Status "$($stage)_requested_unix_ms=$(UnixMs)"
    Add-Status "$($stage)_qpc_ticks=$([Diagnostics.Stopwatch]::GetTimestamp())"
    Add-Status "qpc_frequency_hz=$([Diagnostics.Stopwatch]::Frequency)"
}

function Wpr-Status {
    $state = @(& wpr -status 2>&1)
    if ($LASTEXITCODE -ne 0) { throw "WPR_STATUS_FAILED: exit=$LASTEXITCODE" }
    return ($state -join "`n")
}

function Game-Alive {
    if ($gameId -le 0) { return $false }
    try {
        $process = Get-Process -Id $gameId -ErrorAction Stop
        return -not $process.HasExited
    } catch {
        return $false
    }
}

try {
    while (-not (Test-Path -LiteralPath $capture -PathType Container)) {
        if ((Get-Date) -ge $deadline) { throw 'TIMEOUT: capture folder was not created' }
        Start-Sleep -Milliseconds 250
    }
    $wantedStatus = Join-Path $capture 'etw-hardfault-status.txt'
    foreach ($file in @($wantedStatus, $etl,
            (Join-Path $capture 'etw-before-status.log'),
            (Join-Path $capture 'etw-start.log'),
            (Join-Path $capture 'etw-stop.log'))) {
        if (Test-Path -LiteralPath $file) {
            throw "EXISTING_CAPTURE_ARTIFACT: refusing overwrite: $file"
        }
    }
    # Exclusive creation prevents two elevated helpers from owning one trace.
    $handle = [IO.File]::Open($wantedStatus, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::Read)
    $handle.Dispose()
    $statusFile = $wantedStatus
    Add-Status "requested=$Mode"
    Add-Status 'source=wpr-window.ps1'
    Add-Status "trace_seconds=$TraceSeconds"
    Add-Status "armed_unix_ms=$(UnixMs)"
    Add-Status "capture=$capture"
    $windowFile = Join-Path $capture 'window'
    $pidFile = Join-Path $capture 'game.pid'
    $t0File = Join-Path $capture 't0'
    $window = $null
    while ($null -eq $window) {
        if ((Get-Date) -ge $deadline) { throw 'TIMEOUT: no complete game.pid, t0 and window marker' }
        if ((Test-Path -LiteralPath $windowFile -PathType Leaf) -and
            (Test-Path -LiteralPath $pidFile -PathType Leaf) -and
            (Test-Path -LiteralPath $t0File -PathType Leaf)) {
            $idText = ([string](Get-Content -LiteralPath $pidFile -Raw -ErrorAction SilentlyContinue)).Trim()
            $t0Text = ([string](Get-Content -LiteralPath $t0File -Raw -ErrorAction SilentlyContinue)).Trim()
            $windowText = ([string](Get-Content -LiteralPath $windowFile -Raw -ErrorAction SilentlyContinue)).Trim()
            if ($idText -match '^[0-9]+$' -and $t0Text -match '^[0-9]+$' -and $windowText -match '^\d+\s+\d+$') {
                $gameId = [int]::Parse($idText)
                $t0 = [long]::Parse($t0Text)
                $window = Read-WindowText $windowText
            }
        }
        if ($null -eq $window) { Start-Sleep -Milliseconds 250 }
    }
    $startUnix = $window[0]
    $endUnix = $window[1]
    $triggerMs = Test-WindowBounds $startUnix $endUnix $t0 ([long][DateTimeOffset]::UtcNow.ToUnixTimeSeconds())
    $process = Get-Process -Id $gameId -ErrorAction Stop
    $actual = [IO.Path]::GetFullPath($process.Path)
    $runner = [IO.Path]::GetFullPath((Join-Path (Split-Path $capture -Parent) 'runner\victory.exe'))
    $fresh = [IO.Path]::GetFullPath((Join-Path $capture 'victory.exe'))
    if ($actual -ine $runner -and $actual -ine $fresh) {
        throw "WRONG_PROCESS: pid=$gameId executable=$actual"
    }
    $gameStarted = [DateTimeOffset]::new($process.StartTime.ToUniversalTime()).ToUnixTimeSeconds()
    if ($gameStarted -lt ($t0 - 2) -or $gameStarted -gt $startUnix) {
        throw "REUSED_PID_OR_WRONG_START: pid=$gameId started=$gameStarted t0=$t0"
    }
    Add-Status "game_pid=$gameId"
    Add-Status "game_started_unix=$gameStarted"
    Add-Status "window_start_unix=$startUnix"
    Add-Status "window_end_unix=$endUnix"
    Add-Status "planned_start_unix_ms=$triggerMs"
    Add-Status "state=ARMED"

    while ((UnixMs) -lt $triggerMs) {
        if ((Get-Date) -ge $deadline) { throw 'TIMEOUT: capture did not reach planned trace window' }
        if (-not (Game-Alive)) { throw 'GAME_EXITED_BEFORE_ETW' }
        Start-Sleep -Milliseconds 250
    }
    if ((UnixMs) -gt ($triggerMs + 2000)) {
        throw 'TOO_LATE: refused a shortened ETW slice after scheduled start'
    }
    $startStatus = Wpr-Status
    $startStatus | Set-Content -LiteralPath (Join-Path $capture 'etw-before-status.log')
    if (-not (Is-WprIdle $startStatus)) { throw 'WPR_BUSY_OR_UNKNOWN: existing session untouched' }
    if (-not (Game-Alive)) { throw 'GAME_EXITED_BEFORE_START' }
    Stamp 'start'
    # WPR has one machine-wide capture. This process owns stopping only a
    # successful start made after the explicit idle check above.
    & wpr -start "$profile!$Mode" -filemode > (Join-Path $capture 'etw-start.log') 2>&1
    if ($LASTEXITCODE -ne 0) { throw "WPR_START_FAILED: exit=$LASTEXITCODE" }
    $wprStarted = $true
    $ownsTrace = $true
    Add-Status "start_finished_unix_ms=$(UnixMs)"
    Add-Status 'state=RUNNING'
    $afterStart = Wpr-Status
    if (Is-WprIdle $afterStart) { throw 'WPR_NOT_RUNNING_AFTER_SUCCESSFUL_START' }
    # Wall-clock timestamps aid alignment. Stopwatch bounds duration if the
    # system clock is adjusted while the window is open.
    $startTick = [Diagnostics.Stopwatch]::GetTimestamp()
    $maxTick = $startTick + [long](($TraceSeconds + 5) * [Diagnostics.Stopwatch]::Frequency)
    while ((UnixMs) -lt ($endUnix * 1000L) -and
           [Diagnostics.Stopwatch]::GetTimestamp() -lt $maxTick) {
        if (-not (Game-Alive)) {
            Add-Status 'game_exited_during_trace=true'
            break
        }
        Start-Sleep -Milliseconds 200
    }
} catch {
    $problem = $_.Exception.Message
    Add-Status "error=$problem"
} finally {
    if ($ownsTrace) {
        try {
            $stopStatus = Wpr-Status
            if (Is-WprIdle $stopStatus) {
                $problem = if ($problem) { "$problem; WPR_SESSION_DISAPPEARED" } else { 'WPR_SESSION_DISAPPEARED' }
                Add-Status 'stop_skipped_session_already_idle=true'
            } else {
                Stamp 'stop'
                & wpr -stop $etl > (Join-Path $capture 'etw-stop.log') 2>&1
                if ($LASTEXITCODE -ne 0) { throw "WPR_STOP_FAILED: exit=$LASTEXITCODE" }
                Add-Status "stop_finished_unix_ms=$(UnixMs)"
                if (-not (Test-Path -LiteralPath $etl -PathType Leaf)) { throw 'WPR_STOP_NO_ETL' }
                $ownsTrace = $false
                Add-Status 'result=stopped; etl=cpu-hardfault.etl'
            }
        } catch {
            Add-Status "stop_error=$($_.Exception.Message)"
            $problem = if ($problem) { "$problem; stop=$($_.Exception.Message)" } else { $_.Exception.Message }
        }
    }
    if ($statusFile) {
        Add-Status $(if ($problem) { 'state=FAILED' } else { 'state=COMPLETE' })
    }
}
if ($problem) {
    Write-Error $problem
    exit 1
}
Write-Output "wpr-window: COMPLETE; trace=$etl; pid=$gameId"
