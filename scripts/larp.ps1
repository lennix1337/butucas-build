# Manages Larp (https://github.com/gamingwithhomie/larp, GPL-3.0 community fork of VIctory / CNF)
# as a second engine alongside VIctory. Compatible with Windows PowerShell 5.1 and PowerShell 7.
# Dot-source this file to use its pure functions without running a CLI action.
#   larp.ps1 -List                                    lists releases (newest first), marking installed and latest
#   larp.ps1 -Check                                   prints installed vs latest on one line (exit 0)
#   larp.ps1 -Install <tag|latest>                    downloads FULL windows-nvidia zip, verifies sha256, extracts, carries over configs
#   larp.ps1 -Play [-Version <tag|latest|installed>] [-SeriesS]   installs if missing, links VIctory's saves, then runs series-x.cmd / series-s.cmd
param(
    [switch]$List,
    [string]$Install,
    [switch]$Play,
    [string]$Version = 'latest',
    [switch]$SeriesS,
    [switch]$Check,
    [string]$LarpRoot
)
$ErrorActionPreference = 'Stop'

$script:LarpRepoRoot = Split-Path $PSScriptRoot
$script:LarpConfigFiles = @('options.ini', 'controls.ini', 'game-dir.txt')
$script:LarpDefaultApi = 'https://api.github.com/repos/gamingwithhomie/larp/releases'

# Reuse folders.ps1 (Local-Get) without clobbering the caller's $root or T when dot-sourced by panel.ps1.
if (-not (Get-Command Local-Get -ErrorAction SilentlyContinue)) {
    if (-not (Get-Variable -Name root -Scope Script -ErrorAction SilentlyContinue) -and -not (Get-Variable -Name root -ErrorAction SilentlyContinue)) {
        $root = $script:LarpRepoRoot
    }
    if (-not (Get-Command T -ErrorAction SilentlyContinue)) {
        $script:LarpPt = if ($env:VICTORY_PANEL_LANG) { $env:VICTORY_PANEL_LANG -eq 'pt' } else { 'pt' -in (Get-UICulture).TwoLetterISOLanguageName, (Get-Culture).TwoLetterISOLanguageName }
        function T([string]$a, [string]$b) { if ($script:LarpPt) { $a } else { $b } }
    }
    . (Join-Path $PSScriptRoot 'folders.ps1')
}

function Get-LarpApiUrl {
    if ($env:LARP_RELEASES_API) { return $env:LARP_RELEASES_API }
    return $script:LarpDefaultApi
}

function Get-LarpRoot([string]$Override = '') {
    if ($Override) { return $Override }
    $v = Local-Get 'LARP_ROOT'
    if ($v) { return $v }
    return (Join-Path $env:LOCALAPPDATA 'victory\larp')
}

# Parses tags like v1.1.11, 1.2.0, v1.1.12-rc1 into a comparable record.
function ConvertFrom-LarpTag([string]$Tag) {
    $raw = if ($null -eq $Tag) { '' } else { $Tag.Trim() }
    if ($raw -match '^[vV]?(\d+)\.(\d+)(?:\.(\d+))?(?:\.(\d+))?(?:-([A-Za-z0-9._-]+))?$') {
        return @{
            raw   = $raw
            valid = $true
            major = [int]$Matches[1]
            minor = [int]$Matches[2]
            patch = if ($Matches[3]) { [int]$Matches[3] } else { 0 }
            rev   = if ($Matches[4]) { [int]$Matches[4] } else { 0 }
            pre   = if ($Matches[5]) { $Matches[5] } else { '' }
        }
    }
    return @{ raw = $raw; valid = $false; major = 0; minor = 0; patch = 0; rev = 0; pre = '' }
}

# Compares two Larp tags: returns 1 if A > B, -1 if A < B, 0 if equal.
# Stable releases sort newer than prereleases of the same version; valid tags sort above non-semver labels.
function Compare-LarpTag([string]$A, [string]$B) {
    $pa = ConvertFrom-LarpTag $A
    $pb = ConvertFrom-LarpTag $B
    if ($pa.valid -and -not $pb.valid) { return 1 }
    if (-not $pa.valid -and $pb.valid) { return -1 }
    if (-not $pa.valid -and -not $pb.valid) {
        return [Math]::Sign([StringComparer]::OrdinalIgnoreCase.Compare($pa.raw, $pb.raw))
    }
    foreach ($field in 'major', 'minor', 'patch', 'rev') {
        if ($pa[$field] -ne $pb[$field]) {
            return $(if ($pa[$field] -gt $pb[$field]) { 1 } else { -1 })
        }
    }
    if (-not $pa.pre -and $pb.pre) { return 1 }
    if ($pa.pre -and -not $pb.pre) { return -1 }
    if ($pa.pre -or $pb.pre) {
        return [Math]::Sign([StringComparer]::OrdinalIgnoreCase.Compare($pa.pre, $pb.pre))
    }
    return 0
}

# Sorts tags newest first (descending).
function Sort-LarpTags([string[]]$Tags) {
    $list = New-Object Collections.Generic.List[string]
    foreach ($t in @($Tags)) { if ($t) { $list.Add($t) } }
    for ($i = 0; $i -lt $list.Count; $i++) {
        for ($j = $i + 1; $j -lt $list.Count; $j++) {
            if ((Compare-LarpTag $list[$j] $list[$i]) -gt 0) {
                $tmp = $list[$i]
                $list[$i] = $list[$j]
                $list[$j] = $tmp
            }
        }
    }
    return , $list.ToArray()
}

# Extracts a version tag from BUILD.txt / README.txt text (normalized with leading 'v'), or $null.
function Get-LarpTextVersion([string]$Text) {
    if (-not $Text) { return $null }
    if ($Text -match '(?<![A-Za-z0-9.])v(\d+\.\d+(?:\.\d+)*(?:-[A-Za-z0-9._-]+)?)') {
        return ('v' + $Matches[1])
    }
    if ($Text -match '(?i)(?:version|build|release|larp|cnf)\s*[:=#-]?\s*v?(\d+\.\d+(?:\.\d+)*(?:-[A-Za-z0-9._-]+)?)') {
        return ('v' + $Matches[1])
    }
    if ($Text -match '(?<![A-Za-z0-9.])(\d+\.\d+\.\d+(?:-[A-Za-z0-9._-]+)?)') {
        return ('v' + $Matches[1])
    }
    return $null
}

# Determines a flat install's version tag from BUILD.txt, README.txt or README.md; falls back to 'local'.
function Get-LarpDirVersion([string]$Dir) {
    foreach ($name in 'BUILD.txt', 'README.txt', 'README.md') {
        $p = Join-Path $Dir $name
        if (Test-Path -LiteralPath $p -PathType Leaf) {
            try {
                $txt = [IO.File]::ReadAllText($p)
                $v = Get-LarpTextVersion $txt
                if ($v) { return $v }
            } catch { }
        }
    }
    return 'local'
}

function Test-LarpInstallDir([string]$Dir) {
    if (-not $Dir) { return $false }
    return (Test-Path -LiteralPath (Join-Path $Dir 'bin\larp.exe') -PathType Leaf)
}

# Lists installed Larp versions under $Root (both a flat install at $Root itself and versioned <Root>\<tag> dirs), newest first.
function Get-LarpInstalled([string]$Root) {
    $found = New-Object Collections.Generic.List[hashtable]
    if (-not $Root -or -not (Test-Path -LiteralPath $Root -PathType Container)) {
        return @()
    }
    if (Test-LarpInstallDir $Root) {
        $found.Add(@{
            tag  = (Get-LarpDirVersion $Root)
            path = $Root
            flat = $true
        })
    }
    foreach ($d in @(Get-ChildItem -LiteralPath $Root -Directory -ErrorAction SilentlyContinue)) {
        if ($d.Name.StartsWith('.tmp-')) { continue }
        if (Test-LarpInstallDir $d.FullName) {
            $found.Add(@{
                tag  = $d.Name
                path = $d.FullName
                flat = $false
            })
        }
    }
    # Sort newest first; on an exact tag tie prefer the versioned subdir over a flat install.
    for ($i = 0; $i -lt $found.Count; $i++) {
        for ($j = $i + 1; $j -lt $found.Count; $j++) {
            $cmp = Compare-LarpTag $found[$j].tag $found[$i].tag
            $swap = ($cmp -gt 0) -or ($cmp -eq 0 -and $found[$i].flat -and -not $found[$j].flat)
            if ($swap) {
                $tmp = $found[$i]
                $found[$i] = $found[$j]
                $found[$j] = $tmp
            }
        }
    }
    return @($found.ToArray())
}

# Picks the newest installed entry from a list of installed records, or $null.
function Get-LarpNewestInstalled($Installed) {
    $items = @($Installed | Where-Object { $_ -and $_.tag })
    if (-not $items.Count) { return $null }
    $best = $items[0]
    for ($i = 1; $i -lt $items.Count; $i++) {
        $cmp = Compare-LarpTag $items[$i].tag $best.tag
        if ($cmp -gt 0 -or ($cmp -eq 0 -and $best.flat -and -not $items[$i].flat)) {
            $best = $items[$i]
        }
    }
    return $best
}

# True when an installed version exists and LatestTag is strictly newer than InstalledTag.
function Test-LarpUpdateAvailable([string]$InstalledTag, [string]$LatestTag) {
    if (-not $InstalledTag -or -not $LatestTag) { return $false }
    return ((Compare-LarpTag $LatestTag $InstalledTag) -gt 0)
}

# Pure config carry-over planner: given the filenames present in the newest prior install and VICTORY_GAME_DIR,
# returns which config files to copy and whether game-dir.txt should be written from VICTORY_GAME_DIR.
function Get-LarpCarryOverPlan([string[]]$SourceFiles, [string]$VictoryGameDir = '') {
    $have = @{}
    foreach ($f in @($SourceFiles)) {
        if ($f) { $have[$f.ToLowerInvariant()] = $true }
    }
    $copy = New-Object Collections.Generic.List[string]
    foreach ($name in $script:LarpConfigFiles) {
        if ($have.ContainsKey($name.ToLowerInvariant())) {
            $copy.Add($name)
        }
    }
    $hasGameDir = $copy -contains 'game-dir.txt'
    $writeGameDir = (-not $hasGameDir) -and [bool]($VictoryGameDir -and $VictoryGameDir.Trim())
    return @{
        copy         = @($copy.ToArray())
        writeGameDir = $writeGameDir
        gameDir      = if ($writeGameDir) { $VictoryGameDir.Trim() } else { '' }
    }
}

# Applies config carry-over from $SourceDir into $TargetDir, writing game-dir.txt from $VictoryGameDir when absent.
# Never modifies or deletes anything in $SourceDir.
function Copy-LarpConfigs([string]$SourceDir, [string]$TargetDir, [string]$VictoryGameDir = '') {
    $srcFiles = @()
    if ($SourceDir -and (Test-Path -LiteralPath $SourceDir -PathType Container)) {
        $srcFiles = @(Get-ChildItem -LiteralPath $SourceDir -File -ErrorAction SilentlyContinue | ForEach-Object { $_.Name })
    }
    $plan = Get-LarpCarryOverPlan -SourceFiles $srcFiles -VictoryGameDir $VictoryGameDir
    foreach ($name in $plan.copy) {
        Copy-Item -LiteralPath (Join-Path $SourceDir $name) -Destination (Join-Path $TargetDir $name) -Force
    }
    $gdPath = Join-Path $TargetDir 'game-dir.txt'
    if ($plan.writeGameDir -and -not (Test-Path -LiteralPath $gdPath -PathType Leaf)) {
        [IO.File]::WriteAllText($gdPath, ($plan.gameDir + [Environment]::NewLine), (New-Object Text.UTF8Encoding $false))
    }
    return $plan
}

# Parses GitHub's asset digest ("sha256:<64 hex>") into lowercase 64-char hex, or $null if missing/invalid.
function Parse-LarpSha256Digest([string]$Digest) {
    if (-not $Digest) { return $null }
    if ($Digest.Trim() -match '^sha256:([0-9a-fA-F]{64})$') {
        return $Matches[1].ToLowerInvariant()
    }
    return $null
}

function Get-LarpFileSha256([string]$Path) {
    $fs = [IO.File]::OpenRead($Path)
    try {
        $sha = [Security.Cryptography.SHA256]::Create()
        try {
            return ([BitConverter]::ToString($sha.ComputeHash($fs)) -replace '-', '').ToLowerInvariant()
        } finally {
            $sha.Dispose()
        }
    } finally {
        $fs.Dispose()
    }
}

function Test-LarpFileSha256([string]$Path, [string]$ExpectedDigest) {
    $want = Parse-LarpSha256Digest $ExpectedDigest
    if (-not $want) { return $false }
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) { return $false }
    $got = Get-LarpFileSha256 $Path
    return ($got -eq $want)
}

# Validates a Larp release tag for safe use as a single path segment and CLI argument.
function Test-LarpSafeTag([string]$Tag) {
    if ([string]::IsNullOrEmpty($Tag)) { return $false }
    if ($Tag -eq '.' -or $Tag -eq '..') { return $false }
    if ($Tag.StartsWith('.') -or $Tag.EndsWith('.')) { return $false }
    if ($Tag.Contains('..')) { return $false }
    if ($Tag -match '[/\\:]') { return $false }
    if ($Tag -notmatch '\A[A-Za-z0-9._-]+\z') { return $false }
    return $true
}

# Validates a Larp asset filename for safe use as a single file inside a working directory.
function Test-LarpSafeFileName([string]$Name) {
    if ([string]::IsNullOrWhiteSpace($Name)) { return $false }
    if ($Name.Trim() -ne $Name) { return $false }
    if ($Name -eq '.' -or $Name -eq '..') { return $false }
    if ($Name.StartsWith('.') -or $Name.EndsWith('.')) { return $false }
    if ($Name -match '[/\\:]') { return $false }
    if ($Name.IndexOfAny([IO.Path]::GetInvalidFileNameChars()) -ge 0) { return $false }
    if ([IO.Path]::GetFileName($Name) -ne $Name) { return $false }
    return $true
}

# Verifies that $Child resolves strictly inside $Parent after canonical path normalization.
function Test-LarpPathWithin([string]$Parent, [string]$Child) {
    if ([string]::IsNullOrWhiteSpace($Parent) -or [string]::IsNullOrWhiteSpace($Child)) { return $false }
    $fullParent = [IO.Path]::GetFullPath($Parent)
    $fullChild = [IO.Path]::GetFullPath($Child)
    $sep = [IO.Path]::DirectorySeparatorChar
    $prefix = $fullParent.TrimEnd([IO.Path]::DirectorySeparatorChar, [IO.Path]::AltDirectorySeparatorChar) + $sep
    $cmp = if ($sep -eq '\') { [StringComparison]::OrdinalIgnoreCase } else { [StringComparison]::Ordinal }
    return ($fullChild.StartsWith($prefix, $cmp) -and ($fullChild.Length -gt $prefix.Length))
}

# Verifies that $Url is an absolute HTTPS URL with a non-empty host.
function Test-LarpHttpsUrl([string]$Url) {
    if ([string]::IsNullOrWhiteSpace($Url)) { return $false }
    if ($Url.Trim() -ne $Url) { return $false }
    if ($Url -notmatch '(?i)\Ahttps://') { return $false }
    [Uri]$uri = $null
    if (-not [Uri]::TryCreate($Url, [UriKind]::Absolute, [ref]$uri)) { return $false }
    return ($uri.Scheme -eq 'https' -and -not [string]::IsNullOrWhiteSpace($uri.Host))
}

# Filters raw GitHub releases to those with a windows-nvidia-FULL.zip asset, newest first.
function Select-LarpReleases($RawReleases) {
    $out = New-Object Collections.Generic.List[hashtable]
    foreach ($r in @($RawReleases)) {
        if (-not $r -or $r.draft -or -not $r.tag_name) { continue }
        $tag = [string]$r.tag_name
        if (-not (Test-LarpSafeTag $tag)) { continue }
        $assets = @($r.assets)
        $exactName = "larp-$tag-windows-nvidia-FULL.zip"
        $asset = $assets | Where-Object { (Test-LarpSafeFileName ([string]$_.name)) -and $_.name -eq $exactName } | Select-Object -First 1
        if (-not $asset) {
            $asset = $assets | Where-Object { (Test-LarpSafeFileName ([string]$_.name)) -and $_.name -match '\Alarp-.*-windows-nvidia-FULL\.zip\z' } | Select-Object -First 1
        }
        if (-not $asset -or -not (Test-LarpSafeFileName ([string]$asset.name))) { continue }
        $pub = if ($r.published_at) { [string]$r.published_at } elseif ($r.created_at) { [string]$r.created_at } else { '' }
        $dateStr = ''
        if ($pub) {
            try { $dateStr = [datetime]::Parse($pub, [Globalization.CultureInfo]::InvariantCulture).ToUniversalTime().ToString('yyyy-MM-dd') } catch { $dateStr = $pub.Substring(0, [Math]::Min(10, $pub.Length)) }
        }
        $out.Add(@{
            tag          = $tag
            date         = $dateStr
            published_at = $pub
            prerelease   = [bool]$r.prerelease
            asset_name   = [string]$asset.name
            download_url = [string]$asset.browser_download_url
            size         = [long]$asset.size
            digest       = if ($null -ne $asset.digest) { [string]$asset.digest } else { '' }
        })
    }
    for ($i = 0; $i -lt $out.Count; $i++) {
        for ($j = $i + 1; $j -lt $out.Count; $j++) {
            $cmp = Compare-LarpTag $out[$j].tag $out[$i].tag
            if ($cmp -eq 0) {
                $cmp = [StringComparer]::Ordinal.Compare($out[$j].published_at, $out[$i].published_at)
            }
            if ($cmp -gt 0) {
                $tmp = $out[$i]
                $out[$i] = $out[$j]
                $out[$j] = $tmp
            }
        }
    }
    return @($out.ToArray())
}

function Get-LarpLatestRelease($Releases) {
    $items = @($Releases)
    if (-not $items.Count) { return $null }
    $stable = $items | Where-Object { -not $_.prerelease } | Select-Object -First 1
    if ($stable) { return $stable }
    return $items[0]
}

# Pure resolver for -Play [-Version <tag|latest|installed>].
function Resolve-LarpPlayTarget([string]$WantedVersion, $Installed, [string]$LatestTag = '') {
    $items = @($Installed)
    $want = if ($WantedVersion) { $WantedVersion.Trim() } else { 'latest' }
    if ($want -eq 'installed') {
        $best = Get-LarpNewestInstalled $items
        if ($best) { return @{ tag = $best.tag; path = $best.path; flat = $best.flat; needsInstall = $false } }
        return @{ tag = $(if ($LatestTag) { $LatestTag } else { 'latest' }); path = ''; flat = $false; needsInstall = $true }
    }
    if ($want -eq 'latest') {
        if ($LatestTag) {
            $hit = $items | Where-Object { $_.tag -eq $LatestTag } | Select-Object -First 1
            if ($hit) { return @{ tag = $hit.tag; path = $hit.path; flat = $hit.flat; needsInstall = $false } }
            return @{ tag = $LatestTag; path = ''; flat = $false; needsInstall = $true }
        }
        # Offline fallback: use newest installed if any.
        $best = Get-LarpNewestInstalled $items
        if ($best) { return @{ tag = $best.tag; path = $best.path; flat = $best.flat; needsInstall = $false } }
        return @{ tag = 'latest'; path = ''; flat = $false; needsInstall = $true }
    }
    $exact = $items | Where-Object { $_.tag -eq $want } | Select-Object -First 1
    if ($exact) { return @{ tag = $exact.tag; path = $exact.path; flat = $exact.flat; needsInstall = $false } }
    return @{ tag = $want; path = ''; flat = $false; needsInstall = $true }
}

function Get-LarpReleases([string]$ApiUrl = '') {
    $url = if ($ApiUrl) { $ApiUrl } else { Get-LarpApiUrl }
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    $raw = Invoke-RestMethod -Uri $url -Headers @{ Accept = 'application/vnd.github+json' } -UserAgent 'butucas-build-launcher' -TimeoutSec 15
    return @(Select-LarpReleases $raw)
}

function Install-LarpRelease($Release, [string]$Root, [string]$VictoryGameDir = '', [switch]$AllowLocalFile) {
    if (-not $Release -or -not $Release.tag -or -not $Release.download_url -or -not $Release.asset_name) {
        throw 'Invalid Larp release metadata.'
    }
    if ([string]::IsNullOrWhiteSpace($Root)) {
        throw 'Invalid Larp root directory.'
    }
    $tag = [string]$Release.tag
    if (-not (Test-LarpSafeTag $tag)) {
        throw "Invalid Larp release tag '$tag'; refusing to install."
    }
    $assetName = [string]$Release.asset_name
    if (-not (Test-LarpSafeFileName $assetName)) {
        throw "Invalid Larp asset name '$assetName'; refusing to install."
    }
    $url = [string]$Release.download_url
    $isHttps = Test-LarpHttpsUrl $url
    if (-not $isHttps) {
        if (-not $AllowLocalFile) {
            throw "Unsupported Larp download URL (HTTPS required): $url"
        }
        if ($url -match '(?i)\A[a-z][a-z0-9+.-]*://') {
            throw "Unsupported Larp download URL (HTTPS required): $url"
        }
        if ($url -match '\A[\\/]{2}') {
            throw "Refusing UNC Larp path: $url"
        }
        if ($url -match '\A[A-Za-z]:(?![\\/])') {
            throw "Refusing drive-relative Larp path: $url"
        }
        if (-not (Test-Path -LiteralPath $url -PathType Leaf)) {
            throw "Unsupported Larp download URL: $url"
        }
    }
    $wantHash = Parse-LarpSha256Digest $Release.digest
    if (-not $wantHash) {
        throw "Release $tag asset $assetName has no valid sha256 digest; refusing to install."
    }

    $dest = Join-Path $Root $tag
    if (-not (Test-LarpPathWithin -Parent $Root -Child $dest)) {
        throw "Refusing to install Larp outside root directory: '$dest'."
    }

    $installedBefore = @(Get-LarpInstalled $Root)
    $existing = $installedBefore | Where-Object { $_.tag -eq $tag } | Select-Object -First 1
    if ($existing) {
        Write-Host "Larp $tag is already installed at $($existing.path)."
        return $existing.path
    }
    $newestBefore = Get-LarpNewestInstalled $installedBefore

    if (Test-Path -LiteralPath $dest) {
        throw "Destination '$dest' already exists without bin\larp.exe; refusing to overwrite."
    }
    [void](New-Item -ItemType Directory -Force -Path $Root)

    $work = Join-Path $Root ('.tmp-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
    [void](New-Item -ItemType Directory -Force -Path $work)
    $oldProgress = $ProgressPreference
    $ProgressPreference = 'SilentlyContinue'
    try {
        $zip = Join-Path $work $assetName
        if (-not (Test-LarpPathWithin -Parent $work -Child $zip)) {
            throw "Refusing to write Larp archive outside working directory: '$zip'."
        }
        if ($isHttps) {
            [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
            $mb = if ($Release.size -gt 0) { " ($([math]::Round($Release.size / 1MB, 1)) MB)" } else { '' }
            Write-Host "Downloading Larp $tag$mb..."
            Invoke-WebRequest -Uri $url -OutFile $zip -UserAgent 'butucas-build-launcher' -UseBasicParsing -TimeoutSec 600
        } else {
            Copy-Item -LiteralPath $url -Destination $zip -Force
        }

        if (-not (Test-LarpFileSha256 -Path $zip -ExpectedDigest $Release.digest)) {
            $got = if (Test-Path -LiteralPath $zip) { Get-LarpFileSha256 $zip } else { '<missing>' }
            throw "SHA-256 mismatch for ${assetName}: expected $wantHash, got $got. Refusing to install."
        }
        Write-Host "SHA-256 verified ($tag). Extracting..."

        $extractDir = Join-Path $work 'x'
        [void](New-Item -ItemType Directory -Force -Path $extractDir)
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        $archive = [IO.Compression.ZipFile]::OpenRead($zip)
        try {
            foreach ($entry in $archive.Entries) {
                $target = [IO.Path]::GetFullPath((Join-Path $extractDir $entry.FullName))
                if (-not (Test-LarpPathWithin -Parent $extractDir -Child $target)) {
                    throw "Archive entry '$($entry.FullName)' escapes extraction directory."
                }
            }
        } finally {
            $archive.Dispose()
        }
        [IO.Compression.ZipFile]::ExtractToDirectory($zip, $extractDir)

        # FULL zip contains a Larp\ top folder (fall back to direct or single child folder with bin\larp.exe).
        $payload = $null
        $larpSub = Join-Path $extractDir 'Larp'
        if (Test-LarpInstallDir $larpSub) {
            $payload = $larpSub
        } elseif (Test-LarpInstallDir $extractDir) {
            $payload = $extractDir
        } else {
            $sub = @(Get-ChildItem -LiteralPath $extractDir -Directory | Where-Object { Test-LarpInstallDir $_.FullName }) | Select-Object -First 1
            if ($sub) { $payload = $sub.FullName }
        }
        if (-not $payload) {
            throw "Archive $($Release.asset_name) does not contain bin\larp.exe."
        }

        Move-Item -LiteralPath $payload -Destination $dest
        $prevDir = if ($newestBefore) { $newestBefore.path } else { '' }
        $plan = Copy-LarpConfigs -SourceDir $prevDir -TargetDir $dest -VictoryGameDir $VictoryGameDir
        if ($plan.copy.Count -gt 0) {
            Write-Host ("Carried over from $($newestBefore.tag): " + ($plan.copy -join ', '))
        }
        if ($plan.writeGameDir) {
            Write-Host 'Wrote game-dir.txt from VICTORY_GAME_DIR.'
        }
        Write-Host "Installed Larp $tag in $dest."
        return $dest
    } finally {
        $ProgressPreference = $oldProgress
        Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
    }
}

function Invoke-LarpList([string]$Root) {
    $installed = @(Get-LarpInstalled $Root)
    $instByTag = @{}
    foreach ($i in $installed) {
        if (-not $instByTag.ContainsKey($i.tag)) { $instByTag[$i.tag] = $i }
    }
    $releases = @()
    $offline = $false
    try {
        $releases = @(Get-LarpReleases)
    } catch {
        $offline = $true
        Write-Warning "Could not fetch Larp releases from GitHub: $($_.Exception.Message)"
    }
    $latest = Get-LarpLatestRelease $releases
    $latestTag = if ($latest) { $latest.tag } else { '' }
    $seen = @{}
    $rows = New-Object Collections.Generic.List[hashtable]
    foreach ($r in $releases) {
        $seen[$r.tag] = $true
        $marks = New-Object Collections.Generic.List[string]
        if ($r.tag -eq $latestTag) { $marks.Add('latest') }
        if ($instByTag.ContainsKey($r.tag)) {
            $marks.Add($(if ($instByTag[$r.tag].flat) { 'installed, flat' } else { 'installed' }))
        }
        if ($r.prerelease) { $marks.Add('prerelease') }
        $rows.Add(@{ tag = $r.tag; date = $r.date; marks = @($marks.ToArray()) })
    }
    foreach ($i in $installed) {
        if (-not $seen.ContainsKey($i.tag)) {
            $m = if ($i.flat) { @('installed, flat') } else { @('installed') }
            $rows.Add(@{ tag = $i.tag; date = 'local     '; marks = $m })
        }
    }
    if (-not $rows.Count) {
        if ($offline) { Write-Output 'No Larp versions installed (offline).' }
        else { Write-Output 'No Larp releases found.' }
        return
    }
    foreach ($row in $rows) {
        $tagCol = $row.tag.PadRight(12)
        $dateCol = if ($row.date) { $row.date.PadRight(10) } else { '          ' }
        $markCol = if ($row.marks.Count) { '  [' + ($row.marks -join ', ') + ']' } else { '' }
        Write-Output "$tagCol  $dateCol$markCol"
    }
}

function Invoke-LarpCheck([string]$Root) {
    $installed = @(Get-LarpInstalled $Root)
    $newest = Get-LarpNewestInstalled $installed
    $instTag = if ($newest) { $newest.tag } else { 'none' }
    $latestTag = ''
    try {
        $releases = @(Get-LarpReleases)
        $latest = Get-LarpLatestRelease $releases
        if ($latest) { $latestTag = $latest.tag }
    } catch { }
    if (-not $latestTag) {
        Write-Output "Larp: installed $instTag, latest unknown (offline)"
        return
    }
    if (-not $newest) {
        Write-Output "Larp: installed none, latest $latestTag (not installed)"
    } elseif (Test-LarpUpdateAvailable -InstalledTag $newest.tag -LatestTag $latestTag) {
        Write-Output "Larp: installed $($newest.tag), latest $latestTag (update available)"
    } else {
        Write-Output "Larp: installed $($newest.tag), latest $latestTag (up to date)"
    }
}

function Invoke-LarpInstall([string]$TagOrLatest, [string]$Root) {
    $releases = @(Get-LarpReleases)
    $target = if ($TagOrLatest -eq 'latest') {
        Get-LarpLatestRelease $releases
    } else {
        $releases | Where-Object { $_.tag -eq $TagOrLatest } | Select-Object -First 1
    }
    if (-not $target) {
        throw "Larp release '$TagOrLatest' not found (with a windows-nvidia-FULL.zip asset)."
    }
    $gameDir = Local-Get 'VICTORY_GAME_DIR'
    return (Install-LarpRelease -Release $target -Root $Root -VictoryGameDir $gameDir)
}

# One save for both engines: each title folder with saves under VIctory's data folder is linked
# (a junction) from the Larp install's data folder. Larp saves already there are kept in saves.larp-<time>.
function Get-VictoryDataDir {
    $v = Local-Get 'VICTORY_DATA_DIR'
    if ($v) { return $v }
    return 'D:\VIctory-data\data'
}

function Link-LarpSaves([string]$LarpDataDir, [string]$VictoryDataDir) {
    $linked = @()
    if (-not $VictoryDataDir -or -not (Test-Path -LiteralPath $VictoryDataDir -PathType Container)) { return $linked }
    foreach ($title in Get-ChildItem -LiteralPath $VictoryDataDir -Directory) {
        $src = Join-Path $title.FullName 'saves'
        if (-not (Test-Path -LiteralPath $src -PathType Container)) { continue }
        $dst = Join-Path (Join-Path $LarpDataDir $title.Name) 'saves'
        $item = Get-Item -LiteralPath $dst -Force -ErrorAction SilentlyContinue
        if ($item -and $item.LinkType -eq 'Junction' -and (@($item.Target)[0].TrimEnd('\') -eq $src.TrimEnd('\'))) { continue }
        if ($item) {
            if ($item.LinkType -or @(Get-ChildItem -LiteralPath $dst -Recurse -File -Force).Count) {
                Rename-Item -LiteralPath $dst -NewName ('saves.larp-' + (Get-Date -Format 'yyyyMMdd-HHmmss'))
            } else {
                Remove-Item -LiteralPath $dst -Recurse -Force
            }
        }
        New-Item -ItemType Directory -Force (Split-Path $dst) | Out-Null
        New-Item -ItemType Junction -Path $dst -Target $src | Out-Null
        $linked += $dst
    }
    return $linked
}

function Invoke-LarpPlay([string]$WantedVersion, [switch]$UseSeriesS, [string]$Root) {
    $installed = @(Get-LarpInstalled $Root)
    $releases = @()
    $latestTag = ''
    if ($WantedVersion -eq 'latest' -or ($WantedVersion -eq 'installed' -and -not $installed.Count)) {
        try {
            $releases = @(Get-LarpReleases)
            $latest = Get-LarpLatestRelease $releases
            if ($latest) { $latestTag = $latest.tag }
        } catch {
            if (-not $installed.Count) { throw "Offline and no Larp version is installed: $($_.Exception.Message)" }
        }
    }
    $plan = Resolve-LarpPlayTarget -WantedVersion $WantedVersion -Installed $installed -LatestTag $latestTag
    $targetDir = $plan.path
    if ($plan.needsInstall) {
        if (-not $releases.Count) { $releases = @(Get-LarpReleases) }
        $rel = if ($plan.tag -eq 'latest') {
            Get-LarpLatestRelease $releases
        } else {
            $releases | Where-Object { $_.tag -eq $plan.tag } | Select-Object -First 1
        }
        if (-not $rel) { throw "Larp release '$($plan.tag)' not found." }
        $targetDir = Install-LarpRelease -Release $rel -Root $Root -VictoryGameDir (Local-Get 'VICTORY_GAME_DIR')
    }
    if (-not (Test-LarpInstallDir $targetDir)) {
        throw "Larp install at '$targetDir' is missing bin\larp.exe."
    }
    # Ensure game-dir.txt is present if VICTORY_GAME_DIR is known.
    $gdPath = Join-Path $targetDir 'game-dir.txt'
    if (-not (Test-Path -LiteralPath $gdPath -PathType Leaf)) {
        $vgd = Local-Get 'VICTORY_GAME_DIR'
        if ($vgd) {
            [IO.File]::WriteAllText($gdPath, ($vgd.Trim() + [Environment]::NewLine), (New-Object Text.UTF8Encoding $false))
        }
    }
    [void](Link-LarpSaves -LarpDataDir (Join-Path $targetDir 'data') -VictoryDataDir (Get-VictoryDataDir))
    $cmdName = if ($UseSeriesS) { 'series-s.cmd' } else { 'series-x.cmd' }
    $cmdPath = Join-Path $targetDir $cmdName
    if (-not (Test-Path -LiteralPath $cmdPath -PathType Leaf)) {
        throw "Launcher script '$cmdPath' not found."
    }
    Push-Location -LiteralPath $targetDir
    try {
        & cmd.exe /c $cmdName
        exit $LASTEXITCODE
    } finally {
        Pop-Location
    }
}

# CLI entry point (skipped when dot-sourced).
if ($MyInvocation.InvocationName -ne '.') {
    $resolvedRoot = Get-LarpRoot $LarpRoot
    if ($List) {
        Invoke-LarpList -Root $resolvedRoot
        exit 0
    } elseif ($Check) {
        Invoke-LarpCheck -Root $resolvedRoot
        exit 0
    } elseif ($Install) {
        [void](Invoke-LarpInstall -TagOrLatest $Install -Root $resolvedRoot)
        exit 0
    } elseif ($Play) {
        Invoke-LarpPlay -WantedVersion $Version -UseSeriesS:$SeriesS -Root $resolvedRoot
    } else {
        Write-Host 'Usage: larp.ps1 -List | -Check | -Install <tag|latest> | -Play [-Version <tag|latest|installed>] [-SeriesS]'
        exit 2
    }
}
