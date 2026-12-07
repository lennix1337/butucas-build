# Collector preflight against an already running benign DXGI window.
# This script never starts a game, WPR or another ETW trace and never stops one.
param(
    [Parameter(Mandatory = $true)][ValidateRange(1, 2147483647)][int] $ProcessId,
    [Parameter(Mandatory = $true)][string] $OutputDir,
    [ValidateSet('V2', 'FrameViewV1')][string] $Collector = 'FrameViewV1',
    [ValidateRange(5, 120)][int] $Seconds = 15,
    [string] $PresentMonPath = 'D:\VIctory-data\tools\presentmon\PresentMon-2.6.0-x64.exe',
    [string] $FrameViewPath = 'C:\Program Files\NVIDIA Corporation\FrameViewSDK\bin\PresentMon_x64.exe'
)
$ErrorActionPreference = 'Stop'
$target = Get-Process -Id $ProcessId -ErrorAction Stop
if ($target.ProcessName -ieq 'victory') { throw 'This probe is restricted to a benign stand-in process' }
$admin = ([Security.Principal.WindowsPrincipal] [Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole(
    [Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $admin) { throw 'NOT_ELEVATED: start a separate elevated shell before probing' }
$dir = [IO.Path]::GetFullPath($OutputDir)
if ([IO.Path]::GetFullPath($dir).StartsWith([IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..')), [StringComparison]::OrdinalIgnoreCase)) {
    throw 'Probe artifacts must remain outside the source repository'
}
if (-not (Test-Path -LiteralPath $dir -PathType Container)) { [void](New-Item -ItemType Directory -Path $dir) }
$exe = if ($Collector -eq 'V2') { $PresentMonPath } else { $FrameViewPath }
if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) { throw "Collector missing: $exe" }
$stem = "probe-$Collector-$ProcessId"
$csv = Join-Path $dir "$stem.csv"
$stdout = Join-Path $dir "$stem.stdout.txt"
$stderr = Join-Path $dir "$stem.stderr.txt"
$status = Join-Path $dir "$stem.status.txt"
foreach ($path in @($csv, $stdout, $stderr, $status)) {
    if (Test-Path -LiteralPath $path) { throw "Existing probe output: $path" }
}
$format = if ($Collector -eq 'V2') { @('--v2_metrics', '--write_display_metadata') } else { @('--v1_metrics') }
$session = "VIctoryProbe-$Collector-$ProcessId"
$argsList = @('--process_id', "$ProcessId") + $format + @('--date_time', '--output_file', ('"' + $csv + '"'),
    '--no_console_stats', '--session_name', $session, '--timed', "$Seconds", '--terminate_after_timed')
$qpcHz = [Diagnostics.Stopwatch]::Frequency
$before = [Diagnostics.Stopwatch]::GetTimestamp()
$beforeUtc = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
$proc = Start-Process -FilePath $exe -ArgumentList $argsList -PassThru -Wait -NoNewWindow -RedirectStandardOutput $stdout -RedirectStandardError $stderr
$after = [Diagnostics.Stopwatch]::GetTimestamp()
$afterUtc = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
@(
    "collector=$Collector"
    "process_id=$ProcessId"
    "process_name=$($target.ProcessName)"
    "exit_code=$($proc.ExitCode)"
    "qpc_frequency_hz=$qpcHz"
    "qpc_start_ticks=$before"
    "qpc_start_unix_ms=$beforeUtc"
    "qpc_stop_ticks=$after"
    "qpc_stop_unix_ms=$afterUtc"
) | Set-Content -LiteralPath $status
if ($proc.ExitCode -ne 0) { throw "Collector failed: exit=$($proc.ExitCode) ($stderr)" }
if (-not (Test-Path -LiteralPath $csv -PathType Leaf)) {
    throw "NO_CSV: collector exited 0 but saw no matching presents; inspect $stdout and $status"
}
$header = Get-Content -LiteralPath $csv -TotalCount 1
if ($header -notmatch 'MsBetweenDisplayChange' -or $header -notmatch 'ProcessID') {
    throw "NO_DISPLAY_METRICS: collector CSV lacks necessary fields ($csv)"
}
$script = Join-Path $PSScriptRoot 'display_diagnose.py'
$validation = Join-Path $dir "$stem.validation.txt"
& python -I $script $csv --application "$($target.ProcessName).exe" --pid $ProcessId *> $validation
if ($LASTEXITCODE -ne 0) { throw "INVALID_STREAM: inspect $validation" }
Write-Output "Collector recorded a valid stream: $csv; qualification still requires independently verified focus and display mode"
