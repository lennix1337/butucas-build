# One narrowly scoped foreground reacquisition attempt for a capture-owned
# VIctory process. This cannot authorize a measurement: capture.sh must
# independently re-query GetForegroundWindow and match its game PID afterward.
param(
    [Parameter(Mandatory = $true)][ValidateRange(1, 2147483647)][int] $GamePid,
    [Parameter(Mandatory = $true)][string] $CaptureDir
)
$ErrorActionPreference = 'Stop'
$capture = [IO.Path]::GetFullPath($CaptureDir)
$pidFile = Join-Path $capture 'game.pid'
$t0File = Join-Path $capture 't0'
$ticksFile = Join-Path $capture 'game.started-ticks'
if (-not (Test-Path -LiteralPath $pidFile -PathType Leaf) -or
    -not (Test-Path -LiteralPath $t0File -PathType Leaf) -or
    -not (Test-Path -LiteralPath $ticksFile -PathType Leaf)) {
    throw 'NO_CAPTURE_MARKERS: cannot authorize foreground activation'
}
$writtenPid = 0
$t0 = [long]0
$ticks = [long]0
if (-not [int]::TryParse((Get-Content -LiteralPath $pidFile -Raw).Trim(), [ref] $writtenPid) -or
    -not [long]::TryParse((Get-Content -LiteralPath $t0File -Raw).Trim(), [ref] $t0) -or
    -not [long]::TryParse((Get-Content -LiteralPath $ticksFile -Raw).Trim(), [ref] $ticks) -or
    $writtenPid -ne $GamePid -or $t0 -le 0 -or $ticks -le 0) {
    throw 'PID_OR_TIME_MARKERS_MISMATCH'
}
$profile = Split-Path $capture -Parent
$runner = [IO.Path]::GetFullPath((Join-Path $profile 'runner\victory.exe'))
$fresh = [IO.Path]::GetFullPath((Join-Path $capture 'victory.exe'))
function OwnedGame {
    $game = Get-Process -Id $GamePid -ErrorAction Stop
    $actual = [IO.Path]::GetFullPath($game.Path)
    if ($actual -ine $runner -and $actual -ine $fresh) {
        throw "WRONG_EXECUTABLE: PID $GamePid path=$actual"
    }
    $created = $game.StartTime.ToUniversalTime()
    if ($created.Ticks -ne $ticks) { throw 'WRONG_PROCESS_CREATION_TICKS' }
    $started = [DateTimeOffset]::new($created).ToUnixTimeSeconds()
    if ($started -lt ($t0 - 2) -or $started -gt ($t0 + 30)) {
        throw "WRONG_PROCESS_START: $started != capture $t0"
    }
    return $game
}
$game = OwnedGame
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class VIctoryCaptureForeground {
 [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
 [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
 [DllImport("kernel32.dll")] public static extern uint GetCurrentThreadId();
 [DllImport("user32.dll")] public static extern bool AttachThreadInput(uint a, uint b, bool attach);
 [DllImport("user32.dll")] public static extern bool ShowWindowAsync(IntPtr h, int cmd);
 [DllImport("user32.dll")] public static extern bool BringWindowToTop(IntPtr h);
 [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
 [DllImport("user32.dll")] public static extern void keybd_event(byte key, byte scan, uint flags, UIntPtr extra);
}
'@
function ForegroundPid {
    $id = [uint32]0
    [void][VIctoryCaptureForeground]::GetWindowThreadProcessId(
        [VIctoryCaptureForeground]::GetForegroundWindow(), [ref] $id)
    return [long] $id
}
for ($attempt = 0; $attempt -lt 3; $attempt++) {
    $game = OwnedGame
    $game.Refresh()
    if ($game.HasExited) { throw 'GAME_EXITED_DURING_FOCUS' }
    $handle = $game.MainWindowHandle
    if ($handle -eq [IntPtr]::Zero) { Start-Sleep -Milliseconds 200; continue }
    $targetPid = [uint32]0
    $frontPid = [uint32]0
    $targetThread = [VIctoryCaptureForeground]::GetWindowThreadProcessId($handle, [ref] $targetPid)
    if ($targetPid -ne $GamePid) { throw 'MAIN_WINDOW_PID_MISMATCH' }
    if ((ForegroundPid) -eq $GamePid) {
        [void](OwnedGame)
        Write-Output "FOREGROUND_CONFIRMED: game PID $GamePid"
        return
    }
    $frontThread = [VIctoryCaptureForeground]::GetWindowThreadProcessId(
        [VIctoryCaptureForeground]::GetForegroundWindow(), [ref] $frontPid)
    $current = [VIctoryCaptureForeground]::GetCurrentThreadId()
    $attachedFront = $false
    $attachedGame = $false
    try {
        if ($frontThread -gt 0 -and $frontThread -ne $current) {
            $attachedFront = [VIctoryCaptureForeground]::AttachThreadInput($current, $frontThread, $true)
        }
        if ($targetThread -gt 0 -and $targetThread -ne $current -and $targetThread -ne $frontThread) {
            $attachedGame = [VIctoryCaptureForeground]::AttachThreadInput($current, $targetThread, $true)
        }
        # A notification of the shell that nobody answers keeps the front, and Windows lets only
        # the process of the last input change it: a tap of Alt is that input. The notification
        # is neither read nor answered.
        if ($attempt -gt 0 -and (Get-Process -Id $frontPid -ErrorAction SilentlyContinue).ProcessName -eq 'ShellExperienceHost') {
            [VIctoryCaptureForeground]::keybd_event(0x12, 0, 0, [UIntPtr]::Zero)
            [VIctoryCaptureForeground]::keybd_event(0x12, 0, 2, [UIntPtr]::Zero)
        }
        [void][VIctoryCaptureForeground]::ShowWindowAsync($handle, 9)
        [void][VIctoryCaptureForeground]::BringWindowToTop($handle)
        [void][VIctoryCaptureForeground]::SetForegroundWindow($handle)
    } finally {
        if ($attachedGame) { [void][VIctoryCaptureForeground]::AttachThreadInput($current, $targetThread, $false) }
        if ($attachedFront) { [void][VIctoryCaptureForeground]::AttachThreadInput($current, $frontThread, $false) }
    }
    Start-Sleep -Milliseconds 250
}
[void](OwnedGame)
if ((ForegroundPid) -ne $GamePid) { throw "FOREGROUND_NOT_ACQUIRED: expected PID $GamePid" }
Write-Output "FOREGROUND_CONFIRMED: game PID $GamePid"
