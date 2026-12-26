# Whether a program may be run with administrator rights: only when no ordinary user (or any account that is not
# SYSTEM, Administrators or TrustedInstaller) can change the file, or replace it by writing to one of its folders.
# An elevated process that runs a file an ordinary user can rewrite hands that user administrator rights.
# Dot-source this file; `Test-TrustedExecutable` is the entry, `Find-UntrustedWriter` is the decision on plain data.

# FileSystemRights bits. A file is changed by writing or appending to it, or by deleting it or taking it over; a folder
# above it is enough to replace it when its children can be deleted, or when the folder itself can be taken over.
$script:FileWriteMask = 0x2 -bor 0x4 -bor 0x10 -bor 0x100 -bor 0x10000 -bor 0x40000 -bor 0x80000 -bor 0x10000000 -bor 0x40000000   # WriteData, AppendData, WriteExtendedAttributes, WriteAttributes, Delete, ChangePermissions, TakeOwnership, GENERIC_ALL, GENERIC_WRITE
$script:FolderMask = 0x40 -bor 0x10000 -bor 0x40000 -bor 0x80000 -bor 0x10000000 -bor 0x40000000                                   # DeleteSubdirectoriesAndFiles, Delete, ChangePermissions, TakeOwnership, GENERIC_ALL, GENERIC_WRITE
# (S-1-3-0, CREATOR OWNER, only names whoever owns the object, and the owner is checked on its own.)
$script:TrustedSids = @('S-1-5-18', 'S-1-5-32-544', 'S-1-3-0', 'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464')

# $owner: the SID text of the owner. $rules: objects with Sid (text), Rights (int) and Allow (bool); a rule with
# InheritOnly set is for the children of the object and gives nothing on the object itself (C:\ has one for Authenticated Users).
# Returns the first SID that is not trusted and can change the object, or $null.
function Find-UntrustedWriter([string]$owner, $rules, [int]$mask) {
    if ($owner -and $script:TrustedSids -notcontains $owner) { return $owner }
    foreach ($r in $rules) {
        if ($r.Allow -and -not $r.InheritOnly -and ($r.Rights -band $mask) -and $script:TrustedSids -notcontains $r.Sid) { return $r.Sid }
    }
    $null
}

# $null when the file is safe to run elevated; otherwise the reason, in one sentence.
function Test-TrustedExecutable([string]$path) {
    $full = [IO.Path]::GetFullPath($path)
    if (-not (Test-Path -LiteralPath $full -PathType Leaf)) { return "the file is missing: $full" }
    $object = $full
    $mask = $script:FileWriteMask
    while ($object) {
        $item = Get-Item -LiteralPath $object -Force
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { return "'$object' is a link, so it can point anywhere" }
        $acl = Get-Acl -LiteralPath $object
        $owner = try { $acl.GetOwner([Security.Principal.SecurityIdentifier]).Value } catch { '' }
        if (-not $owner) { return "the owner of '$object' is unknown" }
        $rules = foreach ($a in $acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])) {
            [pscustomobject]@{ Sid = $a.IdentityReference.Value; Rights = [int]$a.FileSystemRights; Allow = ($a.AccessControlType -eq 'Allow'); InheritOnly = [bool]($a.PropagationFlags -band [Security.AccessControl.PropagationFlags]::InheritOnly) }
        }
        $who = Find-UntrustedWriter $owner $rules $mask
        if ($who) { return "'$object' can be changed by $who, not only by administrators" }
        $mask = $script:FolderMask
        $object = [IO.Path]::GetDirectoryName($object)   # Split-Path -LiteralPath -Parent is ambiguous in Windows PowerShell 5.1
    }
    $null
}

# Creates `$path` (it must not exist) with permissions that only SYSTEM and Administrators can change: set at the
# creation, not inherited, so there is no moment in which another account could enter. $readers are SIDs that may only
# read and run what is inside. Windows does not let an ordinary user rename or delete the folder when its parent does not
# give users the right to delete its children (ProgramData does not); a folder that already exists is refused, since
# whoever made it owns it. An elevated process that writes in a folder an ordinary user controls can be sent anywhere
# by a link planted there: it writes only here.
function New-AdminOnlyFolder([string]$path, [string[]]$readers = @()) {
    $security = New-Object Security.AccessControl.DirectorySecurity
    $security.SetAccessRuleProtection($true, $false)
    $inherit = 'ContainerInherit,ObjectInherit'
    foreach ($sid in 'S-1-5-18', 'S-1-5-32-544') {
        $who = New-Object Security.Principal.SecurityIdentifier $sid
        $security.AddAccessRule((New-Object Security.AccessControl.FileSystemAccessRule $who, 'FullControl', $inherit, 'None', 'Allow'))
    }
    foreach ($sid in $readers) {
        $who = New-Object Security.Principal.SecurityIdentifier $sid
        $security.AddAccessRule((New-Object Security.AccessControl.FileSystemAccessRule $who, 'ReadAndExecute', $inherit, 'None', 'Allow'))
    }
    if (Test-Path -LiteralPath $path) { throw "the folder already exists: $path" }
    if ([IO.Directory].GetMethod('CreateDirectory', [Type[]]@([string], [Security.AccessControl.DirectorySecurity]))) {
        [void][IO.Directory]::CreateDirectory($path, $security)
    } else {
        [void][IO.FileSystemAclExtensions]::Create((New-Object IO.DirectoryInfo $path), $security)
    }
}

# $null when the folder belongs to administrators and no other account can change it; otherwise the reason. Run it on
# a folder just made by New-AdminOnlyFolder: the folder could have been made first by an ordinary user in the instant
# between the "does it exist" check and the creation, and then the user owns it and can change its permissions.
function Test-AdminOwned([string]$path) {
    $acl = Get-Acl -LiteralPath $path
    $owner = try { $acl.GetOwner([Security.Principal.SecurityIdentifier]).Value } catch { '' }
    $rules = foreach ($a in $acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])) {
        [pscustomobject]@{ Sid = $a.IdentityReference.Value; Rights = [int]$a.FileSystemRights; Allow = ($a.AccessControlType -eq 'Allow') }
    }
    if (-not $owner) { return "the owner of '$path' is unknown" }
    $who = Find-UntrustedWriter $owner $rules ($script:FolderMask -bor $script:FileWriteMask)
    if ($who) { return "'$path' can be changed by $who, not only by administrators" }
    if (-not $acl.AreAccessRulesProtected) { return "'$path' inherits permissions from its parent" }
    $null
}

# Copies the bytes of an open file into a new file and returns that file open for reading with no sharing for writing
# or deleting. The caller runs the copy, not the original: what runs is what was copied from the checked handle.
function Copy-Pinned([IO.Stream]$source, [string]$destination) {
    $out = [IO.File]::Open($destination, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
    try { $source.CopyTo($out) } finally { $out.Dispose() }
    [IO.File]::Open($destination, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
}

# Known launcher panel.json keys (launcher-native/options.json and scripts/panel.ps1). Only these scalar keys are
# kept when the elevated recorder copies user settings into its world-readable output folder.
$script:AllowedPanelKeys = @(
    'engine', 'console', 'res', 'sr', 'dlss', 'model', 'mip', 'aniso', 'light', 'water', 'hdr', 'screen', 'monitor',
    'vsync', 'aspect', 'cap', 'pacer', 'fg', 'lsfg', 'xessui', 'xessdefer', 'fgui', 'lod', 'card', 'prompts', 'mouse', 'sens',
    'inverty', 'rt', 'reflex', 'framewarp', 'tudo', 'fps', 'stats', 'measure', 'log', '_zoom', '_larpVersion'
)

# $null when $full and every ancestor directory have no ReparsePoint attribute; otherwise the reason, in one sentence.
function Test-NoReparsePoint([string]$full) {
    $object = $full
    while ($object) {
        $item = Get-Item -LiteralPath $object -Force
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { return "'$object' is a link, so it can point anywhere" }
        $parent = [IO.Path]::GetDirectoryName($object)   # Split-Path -LiteralPath -Parent is ambiguous in Windows PowerShell 5.1
        if (-not $parent) { break }
        $object = $parent
    }
    $null
}

# Reads a caller-supplied panel.json safely while elevated: rejects reparse points on the file or any ancestor
# directory (checked before opening and again while the read handle is held open to prevent TOCTOU link swaps),
# rejects non-regular or oversized files, parses bounded strict UTF-8 JSON, and returns only allowlisted scalar keys.
function Read-SafeSettings([string]$path, [int]$maxBytes = 65536) {
    if ([string]::IsNullOrWhiteSpace($path)) { throw 'settings path is empty' }
    $full = [IO.Path]::GetFullPath($path)
    if (-not (Test-Path -LiteralPath $full -PathType Leaf)) { throw "the settings file is missing or not a file: $full" }
    $reparse = Test-NoReparsePoint $full
    if ($reparse) { throw $reparse }
    $leaf = Get-Item -LiteralPath $full -Force
    if ($leaf -isnot [IO.FileInfo] -or ($leaf.Attributes -band ([IO.FileAttributes]::Directory -bor [IO.FileAttributes]::Device))) {
        throw "'$full' is not a regular file"
    }
    $stream = [IO.File]::Open($full, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
    try {
        $reparse = Test-NoReparsePoint $full
        if ($reparse) { throw $reparse }
        $leaf = Get-Item -LiteralPath $full -Force
        if ($leaf -isnot [IO.FileInfo] -or ($leaf.Attributes -band ([IO.FileAttributes]::Directory -bor [IO.FileAttributes]::Device))) {
            throw "'$full' is not a regular file"
        }
        if (-not $stream.CanSeek) { throw "'$full' is not a regular file" }
        if ($stream.Length -gt $maxBytes) { throw "'$full' is larger than $maxBytes bytes" }
        $buf = New-Object byte[] ($maxBytes + 1)
        $total = 0
        while ($total -lt $buf.Length) {
            $read = $stream.Read($buf, $total, $buf.Length - $total)
            if ($read -le 0) { break }
            $total += $read
        }
        if ($total -gt $maxBytes) { throw "'$full' is larger than $maxBytes bytes" }
    } finally {
        $stream.Dispose()
    }
    $utf8 = [Text.UTF8Encoding]::new($false, $true)
    $text = $utf8.GetString($buf, 0, $total).TrimStart([char]0xFEFF)
    $trimmed = $text.Trim()
    if (-not $trimmed.StartsWith('{') -or -not $trimmed.EndsWith('}')) {
        throw "'$full' is not a JSON object"
    }
    $parsed = ConvertFrom-Json -InputObject $trimmed
    if ($parsed -isnot [pscustomobject]) {
        throw "'$full' is not a JSON object"
    }
    $clean = [ordered]@{}
    foreach ($prop in $parsed.PSObject.Properties) {
        if ($script:AllowedPanelKeys -ccontains $prop.Name) {
            $v = $prop.Value
            if ($v -is [string] -or $v -is [bool] -or $v -is [int] -or $v -is [long] -or $v -is [double] -or $v -is [decimal]) {
                $clean[$prop.Name] = $v
            }
        }
    }
    $clean
}

# Validates, sanitizes and re-serializes a settings file into a new destination file (never overwriting an existing one).
function Copy-SafeSettings([string]$sourcePath, [string]$destinationPath, [int]$maxBytes = 65536) {
    $clean = Read-SafeSettings $sourcePath $maxBytes
    $json = ConvertTo-Json -InputObject $clean -Depth 2
    $bytes = [Text.UTF8Encoding]::new($false).GetBytes($json)
    $out = [IO.File]::Open($destinationPath, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
    try {
        $out.Write($bytes, 0, $bytes.Length)
    } finally {
        $out.Dispose()
    }
}
