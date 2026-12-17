# Makes room in memory before the game starts, so it does not begin by paging.
# base-a-1128-1329 started right after a preload with 1.1 to 2.0 GiB free and
# read 10,371 pages a second from the disk (live-main: 1,380), with an 8.7 s
# streaming freeze and p95 60.5 ms against 46.1 for the next run of the exe.
#
# In order:
# 1. An existing process of -Runner blocks cleanup. Path identity alone
#    cannot distinguish an abandoned runner from a player's active game.
# 2. Every process's working set is trimmed (EmptyWorkingSet). The pages go
#    to the standby or modified lists, where they are still in memory, so a
#    process that needs one gets it back without the disk.
# 3. The modified list is written out, so those pages become free to reuse
#    without a write when the game asks for memory.
# 4. The low-priority standby pages (prefetch, background reads) are purged.
#    The normal-priority standby list, which holds the files the title read
#    lately, is kept: purging it makes the game read them from the disk.
#
# Steps 3 and 4 need an elevated shell (the profile privilege); without it they
# are skipped and said so. -Full also purges the whole standby list.
param([string]$Runner, [switch]$Full, [switch]$Quiet, [switch]$IfLow)

# The player session of 12/12 started with 20.4 GiB available and 14.7 GiB
# committed; trimming 107 processes added 2.3 GiB to the modified list and
# did not reduce commitment. Skip this intrusive operation when both forms
# of headroom are ample. This is a launch policy, not a measured RAM saving.
# Unavailable counters retain the old low-headroom cleanup path.
function Test-EnoughRoom($m) {
    return ($null -ne $m -and $m.AvailableMBytes -ge (20 * 1024) -and
        $m.CommitLimit -gt $m.CommittedBytes -and
        ($m.CommitLimit - $m.CommittedBytes) -ge 24GB)
}
function Get-Room {
    try { Get-CimInstance Win32_PerfFormattedData_PerfOS_Memory -ErrorAction Stop | Select-Object -First 1 }
    catch { $null }
}
function Format-Room($m) {
    if ($null -eq $m) { return 'memory figures not read' }
    '{0:N1} GB available, {1:N1} GB modified, {2:N1} GB committed' -f ($m.AvailableMBytes / 1024), ($m.ModifiedPageListBytes / 1GB), ($m.CommittedBytes / 1GB)
}
function Say($s) { if (-not $Quiet) { Write-Output $s } }

if ($Runner) {
    $exe = [System.IO.Path]::GetFullPath($Runner)
    $name = [System.IO.Path]::GetFileNameWithoutExtension($exe)
    $active = @(Get-Process -Name $name -ErrorAction SilentlyContinue | Where-Object { try { $_.Path -ieq $exe } catch { $false } })
    if ($active.Count -ne 0) {
        Say 'memory cleanup refused: matching runner is active; no process stopped'
        exit 2
    }
}
$memory = Get-Room
$before = Format-Room $memory
if ($IfLow -and -not $Full -and (Test-EnoughRoom $memory)) {
    Say "memory cleanup skipped: sufficient startup headroom; $before"
    exit 0
}

Add-Type -ErrorAction SilentlyContinue -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class VictoryMem {
    [DllImport("psapi.dll")] public static extern bool EmptyWorkingSet(IntPtr h);
    [DllImport("ntdll.dll")] public static extern int NtSetSystemInformation(int cls, ref int info, int len);
    [DllImport("advapi32.dll", SetLastError = true)] static extern bool OpenProcessToken(IntPtr p, uint access, out IntPtr t);
    [DllImport("advapi32.dll", SetLastError = true)] static extern bool LookupPrivilegeValue(string s, string n, out long luid);
    [StructLayout(LayoutKind.Sequential, Pack = 4)] struct Tp { public int Count; public long Luid; public int Attr; }
    [DllImport("advapi32.dll", SetLastError = true)] static extern bool AdjustTokenPrivileges(IntPtr t, bool off, ref Tp n, int len, IntPtr prev, IntPtr ret);
    [DllImport("kernel32.dll")] static extern IntPtr GetCurrentProcess();
    public static bool Privilege(string name) {
        IntPtr t; long luid;
        if (!OpenProcessToken(GetCurrentProcess(), 0x28, out t)) return false;
        if (!LookupPrivilegeValue(null, name, out luid)) return false;
        Tp tp = new Tp { Count = 1, Luid = luid, Attr = 2 };
        return AdjustTokenPrivileges(t, false, ref tp, 0, IntPtr.Zero, IntPtr.Zero) && Marshal.GetLastWin32Error() == 0;
    }
    // SystemMemoryListInformation (80): 2 empty working sets, 3 flush modified,
    // 4 purge standby, 5 purge low-priority standby.
    public static int List(int command) { return NtSetSystemInformation(80, ref command, 4); }
}
'@

$trimmed = 0
foreach ($p in Get-Process) {
    try { if ([VictoryMem]::EmptyWorkingSet($p.Handle)) { $trimmed++ } } catch { }
}

$notes = @()
if ([VictoryMem]::Privilege('SeProfileSingleProcessPrivilege')) {
    if ([VictoryMem]::List(3) -eq 0) { $notes += 'modified list written' } else { $notes += 'modified list not written' }
    $purge = if ($Full) { 4 } else { 5 }
    if ([VictoryMem]::List($purge) -eq 0) { $notes += $(if ($Full) { 'standby purged' } else { 'low-priority standby purged' }) } else { $notes += 'standby not purged' }
} else {
    $notes += 'not elevated: modified list and standby left as they were'
}
Start-Sleep -Milliseconds 500
Say ("memory cleaned: 0 stray victory ended, {0} working sets trimmed, {1}; before {2}; after {3}" -f $trimmed, ($notes -join ', '), $before, (Format-Room (Get-Room)))
