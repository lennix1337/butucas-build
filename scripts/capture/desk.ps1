# desk.ps1 <task name> <file.cmd>: runs the file on the desktop somebody is using, from a shell that has none (ssh, session 0), and does not wait.
# schtasks alone does it wrong twice. A task is born at priority 7: below normal for the processor and low for the disk and for memory, and what
# it starts inherits that (23/12: a preload of 4 s stood for over ten minutes on 4 KB reads of the driver's store, its pages taken away meanwhile).
# And "/it" goes to the user's first session, which may be a dead one (0xC0000142): the active one is named here.
param([Parameter(Mandatory)][string]$Name, [Parameter(Mandatory)][string]$File)
$ErrorActionPreference = 'Stop'
$active = quser 2>$null | ForEach-Object { if ($_ -match '\s(\d+)\s+(Active|Ativo)\s') { [int]$Matches[1] } } | Select-Object -First 1
if ($null -eq $active) { 'no active session'; exit 1 }
$service = New-Object -ComObject Schedule.Service
$service.Connect()
$task = $service.NewTask(0)
$task.Principal.LogonType = 3                 # only while the user is logged on
$task.Settings.Priority = 4                   # normal: processor, disk and memory
$task.Settings.ExecutionTimeLimit = 'PT0S'
$task.Settings.DisallowStartIfOnBatteries = $false
$task.Settings.StopIfGoingOnBatteries = $false
$action = $task.Actions.Create(0)
$action.Path = 'cmd.exe'
$action.Arguments = "/c `"$File`""
$made = $service.GetFolder('\').RegisterTaskDefinition($Name, $task, 6, $null, $null, 3)
[void]$made.RunEx($null, 4, $active, $null)   # 4: in the session named
