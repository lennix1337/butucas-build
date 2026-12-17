# The decision of trusted-path.ps1 on plain data: who may change a program that runs with administrator rights.
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'trusted-path.ps1')
$system = 'S-1-5-18'; $admins = 'S-1-5-32-544'; $users = 'S-1-5-32-545'; $authenticated = 'S-1-5-11'; $installer = 'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464'
function Rule($sid, $rights, $allow = $true) { [pscustomobject]@{ Sid = $sid; Rights = [int]$rights; Allow = $allow } }
$read = 0x1200A9; $modify = 0x1301BF; $full = 0x1F01FF
$file = $script:FileWriteMask; $folder = $script:FolderMask

# A Program Files file: administrators and the installer own it, users read.
if (Find-UntrustedWriter $installer @((Rule $installer $full), (Rule $system $full), (Rule $admins $full), (Rule $users $read)) $file) { throw 'a Program Files file must be trusted' }
# The same file, but ordinary users may modify it, or Authenticated Users (the default of a data drive).
if ((Find-UntrustedWriter $admins @((Rule $admins $full), (Rule $users $modify)) $file) -ne $users) { throw 'a file users can modify must be refused' }
if ((Find-UntrustedWriter $admins @((Rule $authenticated $modify)) $folder) -ne $authenticated) { throw 'a folder whose children Authenticated Users can delete must be refused' }
# Owned by a user: the owner can always change the permissions.
if ((Find-UntrustedWriter 'S-1-5-21-1-2-3-1001' @((Rule $admins $full)) $file) -ne 'S-1-5-21-1-2-3-1001') { throw 'a file owned by an ordinary user must be refused' }
# A folder above the file where users may only create folders or read does not let them replace the file.
if (Find-UntrustedWriter $admins @((Rule $users 0x4), (Rule $users $read)) $folder) { throw 'creating subfolders must not count as replacing a file' }
# A deny rule gives nothing, and creator-owner (it names the owner, who is checked on its own) is not a stranger.
if (Find-UntrustedWriter $admins @((Rule $users $modify $false), (Rule 'S-1-3-0' $full)) $file) { throw 'a deny rule or creator-owner must not refuse the file' }
Write-Host 'PASS: only administrators, SYSTEM and the installer may change a program that runs elevated.'

# The folder that runs the copy: only SYSTEM and Administrators may change it, and an ordinary account cannot put a file in it.
if ($IsWindows -or $env:OS -eq 'Windows_NT') {
    $parent = Join-Path ([IO.Path]::GetTempPath()) ('vtp-' + [guid]::NewGuid().ToString('N'))
    [void](New-Item -ItemType Directory $parent)
    try {
        $folder = Join-Path $parent 'closed'
        New-AdminOnlyFolder $folder @('S-1-5-32-545')
        try { New-AdminOnlyFolder $folder; throw 'an existing folder must be refused' } catch { if ($_.Exception.Message -notmatch 'already exists') { throw } }
        $acl = Get-Acl -LiteralPath $folder
        if (-not $acl.AreAccessRulesProtected) { throw 'the admin-only folder must not inherit permissions' }
        $rules = foreach ($a in $acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])) {
            [pscustomobject]@{ Sid = $a.IdentityReference.Value; Rights = [int]$a.FileSystemRights; Allow = ($a.AccessControlType -eq 'Allow') }
        }
        if (Find-UntrustedWriter '' $rules $script:FolderMask) { throw 'the admin-only folder lets a stranger change it' }
        # A folder made first by an ordinary account (here, this one) is not accepted afterwards.
        $mine = Join-Path $parent 'planted'
        [void](New-Item -ItemType Directory $mine)
        if (-not (Test-AdminOwned $mine)) { throw 'a folder owned by an ordinary account must be refused' }
        if (Test-AdminOwned $env:windir) { throw 'the Windows folder is administrators-only' }
        if (-not ($rules | Where-Object { $_.Sid -eq 'S-1-5-32-545' })) { throw 'the readers must be able to read the results' }
        if (Find-UntrustedWriter '' $rules $script:FileWriteMask) { throw 'the admin-only folder lets a stranger write a file' }
        $admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
        if (-not $admin) {
            # The swap itself: an ordinary account cannot create or replace a file there.
            $swapped = $true
            try { [IO.File]::WriteAllText((Join-Path $folder 'PresentMon.exe'), 'x') } catch [UnauthorizedAccessException] { $swapped = $false }
            if ($swapped) { throw 'an ordinary account must not be able to put a file in the admin-only folder' }
        }
    } finally { Remove-Item -LiteralPath $parent -Recurse -Force -ErrorAction SilentlyContinue }
    Write-Host 'PASS: the folder that runs the copy is closed to ordinary accounts.'
}

# The copy is made from the checked handle and held open: a replacement of the copy, or of the original, fails while it runs.
$dir = Join-Path ([IO.Path]::GetTempPath()) ('vtp-' + [guid]::NewGuid().ToString('N'))
[void](New-Item -ItemType Directory $dir)
try {
    $original = Join-Path $dir 'original.exe'
    [IO.File]::WriteAllBytes($original, [byte[]](1..200))
    $source = [IO.File]::Open($original, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
    $copy = Copy-Pinned $source (Join-Path $dir 'copy.exe')
    try {
        $source.Dispose()
        if ([IO.File]::ReadAllBytes($original).Length -ne 200) { throw 'the original must be untouched' }
        $same = Compare-Object ([IO.File]::ReadAllBytes($original)) ([IO.File]::ReadAllBytes($copy.Name))
        if ($same) { throw 'the copy must hold the bytes of the checked file' }
        foreach ($mode in 'write', 'delete') {
            $replaced = $true
            try {
                if ($mode -eq 'write') { [IO.File]::WriteAllBytes($copy.Name, [byte[]](9, 9)) } else { [IO.File]::Delete($copy.Name) }
            } catch [IO.IOException] { $replaced = $false }
            if ($replaced -and ($IsWindows -or $env:OS -eq 'Windows_NT')) { throw "the pinned copy must not be replaceable by $mode" }
        }
    } finally { $copy.Dispose() }
} finally { Remove-Item -LiteralPath $dir -Recurse -Force -ErrorAction SilentlyContinue }
Write-Host 'PASS: the copy holds the checked bytes and is pinned while it runs.'

# What Windows allows while the copy is held open (the review's two doubts, shown rather than assumed): the pinned
# program still starts, and neither it nor a folder above it can be renamed or replaced.
if ($IsWindows -or $env:OS -eq 'Windows_NT') {
    $dir = Join-Path ([IO.Path]::GetTempPath()) ('vtp-' + [guid]::NewGuid().ToString('N'))
    $inner = Join-Path $dir 'inner'
    [void](New-Item -ItemType Directory $inner)
    try {
        $tool = Join-Path $env:windir 'System32\whoami.exe'
        $source = [IO.File]::Open($tool, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
        $copy = Copy-Pinned $source (Join-Path $inner 'PresentMon.exe')
        $source.Dispose()
        try {
            $run = Start-Process -FilePath $copy.Name -PassThru -Wait -NoNewWindow -RedirectStandardOutput (Join-Path $dir 'out.txt')
            if ($run.ExitCode -ne 0) { throw "the pinned copy must start (exit $($run.ExitCode))" }
            if (-not (Get-Content -LiteralPath (Join-Path $dir 'out.txt'))) { throw 'the pinned copy ran but printed nothing' }
            foreach ($move in @{ file = { Rename-Item -LiteralPath $copy.Name -NewName 'x.exe' -ErrorAction Stop }; folder = { Rename-Item -LiteralPath $inner -NewName 'inner2' -ErrorAction Stop }; parent = { Rename-Item -LiteralPath $dir -NewName ($dir + '2') -ErrorAction Stop } }.GetEnumerator()) {
                $moved = $true
                try { & $move.Value } catch { $moved = $false }
                if ($moved) { throw "the $($move.Key) of a running pinned copy must not be renamable" }
            }
        } finally { $copy.Dispose() }
    } finally { Remove-Item -LiteralPath $dir -Recurse -Force -ErrorAction SilentlyContinue }
    Write-Host 'PASS: the pinned copy starts, and it and its folders cannot be renamed while it is held.'
}
