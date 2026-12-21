# Unit tests for scripts/larp.ps1 (no external dependencies; Windows PowerShell 5.1 and PowerShell 7).
#   pwsh -File scripts/test-larp.ps1
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts/test-larp.ps1
param([string]$WorkDir = '')
$ErrorActionPreference = 'Stop'

. (Join-Path $PSScriptRoot 'larp.ps1')

$script:Passed = 0
$script:Failed = 0

function Test-Case([string]$Name, [scriptblock]$Body) {
    try {
        & $Body
        $script:Passed++
        Write-Host "[PASS] $Name" -ForegroundColor Green
    } catch {
        $script:Failed++
        Write-Host "[FAIL] $Name : $($_.Exception.Message)" -ForegroundColor Red
    }
}

function Assert-Eq($Expected, $Actual, [string]$Msg = '') {
    if ($Expected -ne $Actual) {
        $detail = if ($Msg) { "$Msg (expected '$Expected', got '$Actual')" } else { "expected '$Expected', got '$Actual'" }
        throw $detail
    }
}

function Assert-SeqEq($Expected, $Actual, [string]$Msg = '') {
    $e = @($Expected)
    $a = @($Actual)
    if ($e.Count -ne $a.Count) {
        throw "$Msg count mismatch: expected $($e.Count) [$($e -join ', ')], got $($a.Count) [$($a -join ', ')]"
    }
    for ($i = 0; $i -lt $e.Count; $i++) {
        if ($e[$i] -ne $a[$i]) {
            throw "$Msg index ${i}: expected '$($e[$i])', got '$($a[$i])'"
        }
    }
}

function Assert-True([bool]$Cond, [string]$Msg = 'assertion failed') {
    if (-not $Cond) { throw $Msg }
}

$baseTmp = if ($WorkDir) { $WorkDir } else { [IO.Path]::GetTempPath() }
$tmp = Join-Path $baseTmp ('larp-test-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
[void](New-Item -ItemType Directory -Force -Path $tmp)

try {
    Test-Case 'ConvertFrom-LarpTag parses standard, bare, prerelease and invalid tags' {
        $a = ConvertFrom-LarpTag 'v1.1.11'
        Assert-True $a.valid
        Assert-Eq 1 $a.major; Assert-Eq 1 $a.minor; Assert-Eq 11 $a.patch; Assert-Eq '' $a.pre

        $b = ConvertFrom-LarpTag '1.2.0'
        Assert-True $b.valid
        Assert-Eq 1 $b.major; Assert-Eq 2 $b.minor; Assert-Eq 0 $b.patch

        $c = ConvertFrom-LarpTag 'v1.1.12-rc1'
        Assert-True $c.valid
        Assert-Eq 12 $c.patch; Assert-Eq 'rc1' $c.pre

        $d = ConvertFrom-LarpTag 'local'
        Assert-True (-not $d.valid)
    }

    Test-Case 'Compare-LarpTag and Sort-LarpTags order numerically and prefer stable over prerelease' {
        Assert-Eq 1 (Compare-LarpTag 'v1.1.11' 'v1.1.9') 'numeric patch'
        Assert-Eq -1 (Compare-LarpTag 'v1.1.9' 'v1.1.11')
        Assert-Eq 1 (Compare-LarpTag 'v1.2.0' 'v1.1.99')
        Assert-Eq 1 (Compare-LarpTag 'v1.1.12' 'v1.1.12-rc1') 'stable > prerelease'
        Assert-Eq 1 (Compare-LarpTag 'v1.1.12-rc2' 'v1.1.12-rc1')
        Assert-Eq 1 (Compare-LarpTag 'v1.0.0' 'local') 'valid > invalid'
        Assert-Eq 0 (Compare-LarpTag 'v1.1.11' '1.1.11')

        $sorted = Sort-LarpTags @('v1.1.2', 'local', 'v1.1.11', 'v1.1.9', 'v1.2.0-rc1', 'v1.2.0')
        Assert-SeqEq @('v1.2.0', 'v1.2.0-rc1', 'v1.1.11', 'v1.1.9', 'v1.1.2', 'local') $sorted 'sorted tags'
    }

    Test-Case 'Get-LarpTextVersion extracts version tags and ignores unrelated numbers' {
        Assert-Eq 'v1.1.11' (Get-LarpTextVersion 'v1.1.11')
        Assert-Eq 'v1.1.11' (Get-LarpTextVersion "Larp (GPL-3.0, D3D12.1)`nVersion: 1.1.11")
        Assert-Eq 'v1.1.10' (Get-LarpTextVersion 'Build 1.1.10 (Windows 11)')
        Assert-Eq 'v1.2.3-rc1' (Get-LarpTextVersion 'CNF v1.2.3-rc1')
        Assert-Eq $null (Get-LarpTextVersion 'GPL-3.0 on Windows 11 with D3D12.1')
    }

    Test-Case 'Get-LarpInstalled detects flat install (BUILD.txt / README.txt) and versioned subdirs' {
        $root1 = Join-Path $tmp 'root-flat-build'
        [void](New-Item -ItemType Directory -Force -Path (Join-Path $root1 'bin'))
        [IO.File]::WriteAllText((Join-Path $root1 'bin\larp.exe'), 'stub')
        [IO.File]::WriteAllText((Join-Path $root1 'BUILD.txt'), "v1.1.11`n")
        [void](New-Item -ItemType Directory -Force -Path (Join-Path $root1 'v1.1.9\bin'))
        [IO.File]::WriteAllText((Join-Path $root1 'v1.1.9\bin\larp.exe'), 'stub')
        [void](New-Item -ItemType Directory -Force -Path (Join-Path $root1 'v1.1.12\bin'))
        [IO.File]::WriteAllText((Join-Path $root1 'v1.1.12\bin\larp.exe'), 'stub')
        [void](New-Item -ItemType Directory -Force -Path (Join-Path $root1 'cache'))
        [void](New-Item -ItemType Directory -Force -Path (Join-Path $root1 'logs'))

        $inst = @(Get-LarpInstalled $root1)
        Assert-Eq 3 $inst.Count 'expected 3 installs'
        Assert-SeqEq @('v1.1.12', 'v1.1.11', 'v1.1.9') @($inst | ForEach-Object { $_.tag }) 'ordered tags'
        Assert-True (-not $inst[0].flat) 'v1.1.12 is subdir'
        Assert-True $inst[1].flat 'v1.1.11 is flat'
        Assert-Eq $root1 $inst[1].path 'flat path is root'
        Assert-True (-not $inst[2].flat) 'v1.1.9 is subdir'

        $root2 = Join-Path $tmp 'root-flat-readme'
        [void](New-Item -ItemType Directory -Force -Path (Join-Path $root2 'bin'))
        [IO.File]::WriteAllText((Join-Path $root2 'bin\larp.exe'), 'stub')
        [IO.File]::WriteAllText((Join-Path $root2 'README.txt'), "Larp 1.1.10 (GPL-3.0)`n")
        $inst2 = @(Get-LarpInstalled $root2)
        Assert-Eq 1 $inst2.Count
        Assert-Eq 'v1.1.10' $inst2[0].tag
        Assert-True $inst2[0].flat

        $root3 = Join-Path $tmp 'root-flat-fallback'
        [void](New-Item -ItemType Directory -Force -Path (Join-Path $root3 'bin'))
        [IO.File]::WriteAllText((Join-Path $root3 'bin\larp.exe'), 'stub')
        $inst3 = @(Get-LarpInstalled $root3)
        Assert-Eq 'local' $inst3[0].tag
    }

    Test-Case 'Get-LarpNewestInstalled and Test-LarpUpdateAvailable' {
        Assert-Eq $null (Get-LarpNewestInstalled @())
        $list = @(
            @{ tag = 'v1.1.9'; path = 'p9'; flat = $false },
            @{ tag = 'v1.1.11'; path = 'p11'; flat = $true },
            @{ tag = 'v1.1.2'; path = 'p2'; flat = $false }
        )
        $best = Get-LarpNewestInstalled $list
        Assert-Eq 'v1.1.11' $best.tag
        Assert-True $best.flat

        Assert-True (Test-LarpUpdateAvailable -InstalledTag 'v1.1.11' -LatestTag 'v1.1.12')
        Assert-True (-not (Test-LarpUpdateAvailable -InstalledTag 'v1.1.11' -LatestTag 'v1.1.11'))
        Assert-True (-not (Test-LarpUpdateAvailable -InstalledTag 'v1.1.12' -LatestTag 'v1.1.11'))
        Assert-True (-not (Test-LarpUpdateAvailable -InstalledTag '' -LatestTag 'v1.1.12'))
        Assert-True (-not (Test-LarpUpdateAvailable -InstalledTag 'v1.1.11' -LatestTag ''))
    }

    Test-Case 'Get-LarpCarryOverPlan chooses config files and game-dir.txt fallback' {
        $p1 = Get-LarpCarryOverPlan -SourceFiles @('options.ini', 'controls.ini', 'game-dir.txt', 'README.txt') -VictoryGameDir 'X:\Game'
        Assert-SeqEq @('options.ini', 'controls.ini', 'game-dir.txt') $p1.copy 'all three carried'
        Assert-True (-not $p1.writeGameDir) 'game-dir.txt already carried'

        $p2 = Get-LarpCarryOverPlan -SourceFiles @('options.ini') -VictoryGameDir 'X:\Game'
        Assert-SeqEq @('options.ini') $p2.copy 'only options.ini carried'
        Assert-True $p2.writeGameDir 'write game-dir.txt from VICTORY_GAME_DIR'
        Assert-Eq 'X:\Game' $p2.gameDir

        $p3 = Get-LarpCarryOverPlan -SourceFiles @() -VictoryGameDir 'X:\Game'
        Assert-Eq 0 $p3.copy.Count
        Assert-True $p3.writeGameDir

        $p4 = Get-LarpCarryOverPlan -SourceFiles @() -VictoryGameDir ''
        Assert-Eq 0 $p4.copy.Count
        Assert-True (-not $p4.writeGameDir)
    }

    Test-Case 'Select-LarpReleases filters drafts and non-nvidia-FULL assets and sorts newest first' {
        $fakeHash = 'sha256:' + ('a' * 64)
        $raw = @(
            @{ tag_name = 'v1.1.9'; draft = $false; prerelease = $false; published_at = '2026-11-20T00:00:00Z'; assets = @(
                @{ name = 'larp-v1.1.9-windows-nvidia-UPDATE.zip'; browser_download_url = 'u0'; size = 10; digest = $fakeHash },
                @{ name = 'larp-v1.1.9-windows-nvidia-FULL.zip'; browser_download_url = 'u9'; size = 100; digest = $fakeHash }
            ) },
            @{ tag_name = 'v1.1.12-draft'; draft = $true; prerelease = $false; published_at = '2026-12-05T00:00:00Z'; assets = @(
                @{ name = 'larp-v1.1.12-draft-windows-nvidia-FULL.zip'; browser_download_url = 'ud'; size = 100; digest = $fakeHash }
            ) },
            @{ tag_name = 'v1.1.13-amd'; draft = $false; prerelease = $true; published_at = '2026-12-06T00:00:00Z'; assets = @(
                @{ name = 'larp-v1.1.13-amd-windows-amd-FULL.zip'; browser_download_url = 'ua'; size = 100; digest = $fakeHash }
            ) },
            @{ tag_name = 'v1.1.11'; draft = $false; prerelease = $false; published_at = '2026-12-01T12:00:00Z'; assets = @(
                @{ name = 'larp-v1.1.11-linux-proton-FULL.zip'; browser_download_url = 'ul'; size = 100; digest = $fakeHash },
                @{ name = 'larp-v1.1.11-windows-nvidia-FULL.zip'; browser_download_url = 'u11'; size = 200; digest = $fakeHash }
            ) }
        )
        $rels = @(Select-LarpReleases $raw)
        Assert-Eq 2 $rels.Count 'draft and amd-only filtered out'
        Assert-SeqEq @('v1.1.11', 'v1.1.9') @($rels | ForEach-Object { $_.tag })
        Assert-Eq '2026-12-01' $rels[0].date
        Assert-Eq 'u11' $rels[0].download_url
        Assert-Eq 'v1.1.11' (Get-LarpLatestRelease $rels).tag
    }

    Test-Case 'Resolve-LarpPlayTarget handles latest, installed, specific tag and offline fallback' {
        $inst = @(@{ tag = 'v1.1.11'; path = 'P:\v1.1.11'; flat = $false })

        $r1 = Resolve-LarpPlayTarget -WantedVersion 'latest' -Installed $inst -LatestTag 'v1.1.12'
        Assert-True $r1.needsInstall; Assert-Eq 'v1.1.12' $r1.tag

        $r2 = Resolve-LarpPlayTarget -WantedVersion 'latest' -Installed $inst -LatestTag 'v1.1.11'
        Assert-True (-not $r2.needsInstall); Assert-Eq 'P:\v1.1.11' $r2.path

        $r3 = Resolve-LarpPlayTarget -WantedVersion 'latest' -Installed $inst -LatestTag ''
        Assert-True (-not $r3.needsInstall) 'offline falls back to installed'
        Assert-Eq 'v1.1.11' $r3.tag

        $r4 = Resolve-LarpPlayTarget -WantedVersion 'installed' -Installed $inst -LatestTag 'v1.1.12'
        Assert-True (-not $r4.needsInstall); Assert-Eq 'v1.1.11' $r4.tag

        $r5 = Resolve-LarpPlayTarget -WantedVersion 'v1.1.10' -Installed $inst -LatestTag 'v1.1.12'
        Assert-True $r5.needsInstall; Assert-Eq 'v1.1.10' $r5.tag
    }

    Test-Case 'Parse-LarpSha256Digest and Test-LarpFileSha256 verify real hash and reject mismatch' {
        $goodFormat = 'sha256:' + ('A' * 64)
        Assert-Eq ('a' * 64) (Parse-LarpSha256Digest $goodFormat)
        Assert-Eq $null (Parse-LarpSha256Digest ('a' * 64))
        Assert-Eq $null (Parse-LarpSha256Digest 'sha256:short')
        Assert-Eq $null (Parse-LarpSha256Digest '')

        $sample = Join-Path $tmp 'sample.txt'
        [IO.File]::WriteAllText($sample, 'larp-digest-check')
        $realHash = Get-LarpFileSha256 $sample
        Assert-True (Test-LarpFileSha256 -Path $sample -ExpectedDigest ("sha256:$realHash"))
        Assert-True (-not (Test-LarpFileSha256 -Path $sample -ExpectedDigest ('sha256:' + ('0' * 64))))
    }

    Test-Case 'Install-LarpRelease verifies digest, extracts Larp\, preserves flat install and carries configs' {
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        $srcZipDir = Join-Path $tmp 'zip-src'
        [void](New-Item -ItemType Directory -Force -Path (Join-Path $srcZipDir 'Larp\bin'))
        [IO.File]::WriteAllText((Join-Path $srcZipDir 'Larp\bin\larp.exe'), 'new-binary')
        [IO.File]::WriteAllText((Join-Path $srcZipDir 'Larp\options.ini'), "stock=1`n")
        [IO.File]::WriteAllText((Join-Path $srcZipDir 'Larp\series-x.cmd'), "@echo off`n")
        [IO.File]::WriteAllText((Join-Path $srcZipDir 'Larp\series-s.cmd'), "@echo off`n")
        $zipPath = Join-Path $tmp 'larp-v1.1.12-windows-nvidia-FULL.zip'
        [IO.Compression.ZipFile]::CreateFromDirectory($srcZipDir, $zipPath)
        $zipHash = Get-LarpFileSha256 $zipPath

        # Existing flat install with player's configs
        $larpRoot = Join-Path $tmp 'larp-root'
        [void](New-Item -ItemType Directory -Force -Path (Join-Path $larpRoot 'bin'))
        [IO.File]::WriteAllText((Join-Path $larpRoot 'bin\larp.exe'), 'old-flat-binary')
        [IO.File]::WriteAllText((Join-Path $larpRoot 'BUILD.txt'), "v1.1.11`n")
        [IO.File]::WriteAllText((Join-Path $larpRoot 'options.ini'), "player_opt=42`n")
        [IO.File]::WriteAllText((Join-Path $larpRoot 'controls.ini'), "jump=space`n")
        [IO.File]::WriteAllText((Join-Path $larpRoot 'game-dir.txt'), "X:\MyTitle`n")

        # Bad digest must be refused
        $badRel = @{ tag = 'v1.1.12'; asset_name = 'larp-v1.1.12-windows-nvidia-FULL.zip'; download_url = $zipPath; size = 0; digest = ('sha256:' + ('0' * 64)) }
        $threw = $false
        try { [void](Install-LarpRelease -Release $badRel -Root $larpRoot -VictoryGameDir '' -AllowLocalFile) } catch { $threw = $true }
        Assert-True $threw 'mismatched digest must throw'
        Assert-True (-not (Test-Path (Join-Path $larpRoot 'v1.1.12'))) 'failed install must not create destination'

        # Good digest installs cleanly alongside flat install
        $goodRel = @{ tag = 'v1.1.12'; asset_name = 'larp-v1.1.12-windows-nvidia-FULL.zip'; download_url = $zipPath; size = 0; digest = "sha256:$zipHash" }
        $dest = Install-LarpRelease -Release $goodRel -Root $larpRoot -VictoryGameDir 'X:\Fallback' -AllowLocalFile
        Assert-Eq (Join-Path $larpRoot 'v1.1.12') $dest
        Assert-Eq 'old-flat-binary' ([IO.File]::ReadAllText((Join-Path $larpRoot 'bin\larp.exe'))) 'flat install untouched'
        Assert-Eq 'new-binary' ([IO.File]::ReadAllText((Join-Path $dest 'bin\larp.exe')))
        Assert-True (([IO.File]::ReadAllText((Join-Path $dest 'options.ini'))).Contains('player_opt=42')) 'options.ini carried over'
        Assert-True (([IO.File]::ReadAllText((Join-Path $dest 'controls.ini'))).Contains('jump=space')) 'controls.ini carried over'
        Assert-True (([IO.File]::ReadAllText((Join-Path $dest 'game-dir.txt'))).Contains('X:\MyTitle')) 'game-dir.txt carried over'

        # Fresh root with no prior install writes game-dir.txt from VICTORY_GAME_DIR
        $freshRoot = Join-Path $tmp 'larp-fresh'
        $dest2 = Install-LarpRelease -Release $goodRel -Root $freshRoot -VictoryGameDir 'X:\FromVictory' -AllowLocalFile
        Assert-Eq 'X:\FromVictory' ([IO.File]::ReadAllText((Join-Path $dest2 'game-dir.txt')).Trim())
    }

    Test-Case 'Test-LarpSafeTag, Test-LarpSafeFileName, Test-LarpPathWithin, and Test-LarpHttpsUrl reject unsafe inputs' {
        foreach ($okTag in @('v1.1.11', '1.2.0', 'v1.2.0-rc1', 'latest', 'local')) {
            Assert-True (Test-LarpSafeTag $okTag) "tag '$okTag' should be allowed"
        }
        foreach ($badTag in @('', '.', '..', '../escape', '..\escape', 'a/b', 'a\b', '.hidden', 'v1.0.', 'C:foo', 'v1..2', "v1.1.11`n")) {
            Assert-True (-not (Test-LarpSafeTag $badTag)) "tag '$badTag' must be rejected"
        }

        foreach ($okName in @('larp-v1.1.11-windows-nvidia-FULL.zip', 'larp-v1.2.0-rc1-windows-nvidia-FULL.zip')) {
            Assert-True (Test-LarpSafeFileName $okName) "filename '$okName' should be allowed"
        }
        foreach ($badName in @('', '.', '..', '../evil.zip', '..\evil.zip', 'a/b.zip', 'a\b.zip', '.evil.zip', 'evil.zip.', 'evil.zip ', 'C:evil.zip', '\\host\share\evil.zip')) {
            Assert-True (-not (Test-LarpSafeFileName $badName)) "filename '$badName' must be rejected"
        }

        $baseRoot = Join-Path $tmp 'contain-root'
        Assert-True (Test-LarpPathWithin -Parent $baseRoot -Child (Join-Path $baseRoot 'v1.1.12')) 'direct child allowed'
        Assert-True (-not (Test-LarpPathWithin -Parent $baseRoot -Child $baseRoot)) 'parent itself rejected'
        Assert-True (-not (Test-LarpPathWithin -Parent $baseRoot -Child ($baseRoot + '-sibling'))) 'sibling prefix rejected'
        Assert-True (-not (Test-LarpPathWithin -Parent $baseRoot -Child (Join-Path $baseRoot '..\escape'))) 'parent traversal rejected'

        Assert-True (Test-LarpHttpsUrl 'https://github.com/gamingwithhomie/larp/releases/download/v1.1.11/larp.zip')
        Assert-True (-not (Test-LarpHttpsUrl 'http://github.com/gamingwithhomie/larp/releases/download/v1.1.11/larp.zip'))
        Assert-True (-not (Test-LarpHttpsUrl 'https://'))
        Assert-True (-not (Test-LarpHttpsUrl '\\host\share\larp.zip'))
        Assert-True (-not (Test-LarpHttpsUrl 'C:\temp\larp.zip'))
    }

    Test-Case 'Select-LarpReleases rejects unsafe tags and traversal asset names' {
        $fakeHash = 'sha256:' + ('b' * 64)
        $raw = @(
            @{ tag_name = '../escape'; draft = $false; prerelease = $false; published_at = '2026-12-01T00:00:00Z'; assets = @(
                @{ name = 'larp-v1.1.11-windows-nvidia-FULL.zip'; browser_download_url = 'https://example.invalid/a.zip'; size = 10; digest = $fakeHash }
            ) },
            @{ tag_name = '..'; draft = $false; prerelease = $false; published_at = '2026-12-01T00:00:00Z'; assets = @(
                @{ name = 'larp-v1.1.11-windows-nvidia-FULL.zip'; browser_download_url = 'https://example.invalid/b.zip'; size = 10; digest = $fakeHash }
            ) },
            @{ tag_name = 'a/b'; draft = $false; prerelease = $false; published_at = '2026-12-01T00:00:00Z'; assets = @(
                @{ name = 'larp-v1.1.11-windows-nvidia-FULL.zip'; browser_download_url = 'https://example.invalid/c.zip'; size = 10; digest = $fakeHash }
            ) },
            @{ tag_name = 'v1.1.12'; draft = $false; prerelease = $false; published_at = '2026-12-02T00:00:00Z'; assets = @(
                @{ name = 'larp-../../evil-windows-nvidia-FULL.zip'; browser_download_url = 'https://example.invalid/d.zip'; size = 10; digest = $fakeHash },
                @{ name = 'larp-..\..\evil-windows-nvidia-FULL.zip'; browser_download_url = 'https://example.invalid/e.zip'; size = 10; digest = $fakeHash }
            ) },
            @{ tag_name = 'v1.1.11'; draft = $false; prerelease = $false; published_at = '2026-12-03T00:00:00Z'; assets = @(
                @{ name = 'larp-v1.1.11-windows-nvidia-FULL.zip'; browser_download_url = 'https://example.invalid/ok.zip'; size = 10; digest = $fakeHash }
            ) }
        )
        $rels = @(Select-LarpReleases $raw)
        Assert-Eq 1 $rels.Count 'only safe release must remain'
        Assert-Eq 'v1.1.11' $rels[0].tag
    }

    Test-Case 'Install-LarpRelease rejects traversal tags/assets, http URLs, and unapproved local/UNC paths before writing files' {
        $fakeHash = 'sha256:' + ('c' * 64)
        $localZip = Join-Path $tmp 'unapproved-local.zip'
        [IO.File]::WriteAllText($localZip, 'stub')
        $guardRoot = Join-Path $tmp 'larp-guard-root'

        $badCases = @(
            @{ name = 'tag ../escape'; rel = @{ tag = '../escape'; asset_name = 'larp-v1-windows-nvidia-FULL.zip'; download_url = $localZip; size = 0; digest = $fakeHash }; allowLocal = $true },
            @{ name = 'tag a/b'; rel = @{ tag = 'a/b'; asset_name = 'larp-v1-windows-nvidia-FULL.zip'; download_url = $localZip; size = 0; digest = $fakeHash }; allowLocal = $true },
            @{ name = 'tag ..'; rel = @{ tag = '..'; asset_name = 'larp-v1-windows-nvidia-FULL.zip'; download_url = $localZip; size = 0; digest = $fakeHash }; allowLocal = $true },
            @{ name = 'tag trailing dot'; rel = @{ tag = 'v1.1.12.'; asset_name = 'larp-v1-windows-nvidia-FULL.zip'; download_url = $localZip; size = 0; digest = $fakeHash }; allowLocal = $true },
            @{ name = 'tag drive prefix'; rel = @{ tag = 'C:foo'; asset_name = 'larp-v1-windows-nvidia-FULL.zip'; download_url = $localZip; size = 0; digest = $fakeHash }; allowLocal = $true },
            @{ name = 'traversal asset_name'; rel = @{ tag = 'v1.1.12'; asset_name = '../evil.zip'; download_url = $localZip; size = 0; digest = $fakeHash }; allowLocal = $true },
            @{ name = 'separator asset_name'; rel = @{ tag = 'v1.1.12'; asset_name = 'sub\evil.zip'; download_url = $localZip; size = 0; digest = $fakeHash }; allowLocal = $true },
            @{ name = 'http URL'; rel = @{ tag = 'v1.1.12'; asset_name = 'larp-v1.1.12-windows-nvidia-FULL.zip'; download_url = 'http://example.invalid/larp.zip'; size = 0; digest = $fakeHash }; allowLocal = $false },
            @{ name = 'http URL with -AllowLocalFile'; rel = @{ tag = 'v1.1.12'; asset_name = 'larp-v1.1.12-windows-nvidia-FULL.zip'; download_url = 'http://example.invalid/larp.zip'; size = 0; digest = $fakeHash }; allowLocal = $true },
            @{ name = 'local file without -AllowLocalFile'; rel = @{ tag = 'v1.1.12'; asset_name = 'larp-v1.1.12-windows-nvidia-FULL.zip'; download_url = $localZip; size = 0; digest = $fakeHash }; allowLocal = $false },
            @{ name = 'UNC path without -AllowLocalFile'; rel = @{ tag = 'v1.1.12'; asset_name = 'larp-v1.1.12-windows-nvidia-FULL.zip'; download_url = '\\127.0.0.1\share\larp.zip'; size = 0; digest = $fakeHash }; allowLocal = $false },
            @{ name = 'UNC path with -AllowLocalFile'; rel = @{ tag = 'v1.1.12'; asset_name = 'larp-v1.1.12-windows-nvidia-FULL.zip'; download_url = '\\127.0.0.1\share\larp.zip'; size = 0; digest = $fakeHash }; allowLocal = $true },
            @{ name = 'drive-relative path with -AllowLocalFile'; rel = @{ tag = 'v1.1.12'; asset_name = 'larp-v1.1.12-windows-nvidia-FULL.zip'; download_url = 'C:larp.zip'; size = 0; digest = $fakeHash }; allowLocal = $true }
        )

        foreach ($c in $badCases) {
            $threw = $false
            try {
                if ($c.allowLocal) {
                    [void](Install-LarpRelease -Release $c.rel -Root $guardRoot -VictoryGameDir '' -AllowLocalFile)
                } else {
                    [void](Install-LarpRelease -Release $c.rel -Root $guardRoot -VictoryGameDir '')
                }
            } catch {
                $threw = $true
            }
            Assert-True $threw "case '$($c.name)' must throw"
            Assert-True (-not (Test-Path -LiteralPath $guardRoot)) "case '$($c.name)' must not create root or files"
        }
    }
} finally {
    Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue
}

# One save for both engines (junctions; Windows only).
$saveTmp = Join-Path ([IO.Path]::GetTempPath()) ('larp-saves-' + [guid]::NewGuid().ToString('N'))
try {
    Test-Case 'Link-LarpSaves shares VIctory saves, keeps Larp saves and is idempotent' {
        $vic = Join-Path $saveTmp 'victory-data'
        $larp = Join-Path $saveTmp 'larp-data'
        $src = Join-Path $vic 'TITLE1\saves\slot'
        New-Item -ItemType Directory -Force $src, (Join-Path $vic 'NOSAVES') | Out-Null
        [IO.File]::WriteAllText((Join-Path $src 'save.bin'), 'victory-save')
        New-Item -ItemType Directory -Force (Join-Path $larp 'TITLE1\saves\slot') | Out-Null
        [IO.File]::WriteAllText((Join-Path $larp 'TITLE1\saves\slot\old.bin'), 'larp-save')

        $linked = @(Link-LarpSaves -LarpDataDir $larp -VictoryDataDir $vic)
        Assert-Eq 1 $linked.Count 'only titles with saves are linked'
        $dst = Join-Path $larp 'TITLE1\saves'
        Assert-Eq 'Junction' (Get-Item -LiteralPath $dst -Force).LinkType
        Assert-Eq 'victory-save' ([IO.File]::ReadAllText((Join-Path $dst 'slot\save.bin'))) 'Larp reads the VIctory save'
        [IO.File]::WriteAllText((Join-Path $dst 'slot\new.bin'), 'from-larp')
        Assert-True (Test-Path (Join-Path $src 'new.bin')) 'a save written by Larp lands in VIctory'
        $kept = @(Get-ChildItem -LiteralPath (Join-Path $larp 'TITLE1') -Directory -Filter 'saves.larp-*')
        Assert-Eq 1 $kept.Count 'existing Larp saves are kept aside'
        Assert-Eq 'larp-save' ([IO.File]::ReadAllText((Join-Path $kept[0].FullName 'slot\old.bin')))

        Assert-Eq 0 @(Link-LarpSaves -LarpDataDir $larp -VictoryDataDir $vic).Count 'second run changes nothing'
        Assert-Eq 0 @(Link-LarpSaves -LarpDataDir $larp -VictoryDataDir (Join-Path $saveTmp 'missing')).Count 'missing VIctory data is a no-op'
    }
} finally {
    Get-ChildItem -LiteralPath $saveTmp -Recurse -Force -ErrorAction SilentlyContinue | Where-Object { $_.LinkType } | ForEach-Object { [IO.Directory]::Delete($_.FullName) }
    Remove-Item -LiteralPath $saveTmp -Recurse -Force -ErrorAction SilentlyContinue
}

Write-Host ''
Write-Host "Results: $script:Passed passed, $script:Failed failed."
if ($script:Failed -gt 0) { exit 1 }
exit 0
