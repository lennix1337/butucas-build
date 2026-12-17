# A recording that begins after the game keeps its gameplay figures honest.
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'measure-timing.ps1')
$t = [datetime]::new(2026, 1, 1, 12, 0, 0, [DateTimeKind]::Utc)
if ((Get-LateSeconds $t $t.AddSeconds(40)) -ne 40) { throw 'late seconds' }
if ((Get-LateSeconds $t $t.AddSeconds(-3)) -ne 0) { throw 'a recording cannot start before the game' }
if ((Get-EffectiveSkip 60 0) -ne 60) { throw 'on time: skip all 60 s' }
if ((Get-EffectiveSkip 60 40) -ne 20) { throw '40 s late: only 20 s of the CSV are still loading' }
if ((Get-EffectiveSkip 60 90) -ne 0) { throw 'later than the skip: nothing left to skip' }

# The same through the script: rows from second 0 to 99, one per second; with a late start of 40 s the gameplay
# figures begin at CSV second 20, so 80 frames (not 40).
$csv = Join-Path ([IO.Path]::GetTempPath()) ("vmt-" + [guid]::NewGuid().ToString('N') + '.csv')
try {
    $start = [datetime]::new(2026, 1, 1, 12, 0, 0, [DateTimeKind]::Utc)
    $rows = foreach ($i in 0..99) { [pscustomobject]@{ CPUStartDateTime = $start.AddSeconds($i).ToString('o'); DisplayedTime = '16.7'; FrameTime = '16.7' } }
    $rows | Export-Csv -LiteralPath $csv -NoTypeInformation
    $out = & (Join-Path $PSScriptRoot 'measure.ps1') -Summarize $csv -SkipSeconds (Get-EffectiveSkip 60 40)
    if (($out -join "`n") -notmatch 'after the first 20 s: 80 frames') { throw "the gameplay figures must hold 80 frames after a 40 s late start:`n$out" }
} finally { Remove-Item -LiteralPath $csv -Force -ErrorAction SilentlyContinue }
Write-Host 'PASS: a recording that begins after the game skips only what is still left of the loading.'

# The recorder runs elevated: it refuses to write anywhere but a new VIctoryMeasure-* folder under the shared data folder.
foreach ($bad in ((Join-Path ([IO.Path]::GetTempPath()) 'VIctoryMeasure-1'), (Join-Path ([Environment]::GetFolderPath('CommonApplicationData')) 'elsewhere'), (Join-Path (Join-Path ([Environment]::GetFolderPath('CommonApplicationData')) 'x') 'VIctoryMeasure-1'))) {
    $said = ''
    try { & (Join-Path $PSScriptRoot 'measure.ps1') -OutDir $bad } catch { $said = $_.Exception.Message }
    if ($said -notmatch 'OUTDIR_NOT_SAFE') { throw "an out folder of '$bad' must be refused, got: $said" }
}
Write-Host 'PASS: the elevated recorder writes only in its own folder under the shared data folder.'

# When the recorder refuses its folder, the reason goes to measure-status.txt (so the launcher stops saying "asking"),
# but only into a folder that passes the safety check; a folder an ordinary user could have prepared gets nothing.
$dir = Join-Path ([IO.Path]::GetTempPath()) ('vmr-' + [guid]::NewGuid().ToString('N'))
try {
    New-Item -ItemType Directory -Path $dir | Out-Null
    Write-RefusalNote $dir 'OUTDIR_NOT_SAFE: owned by someone else' { param($f) 'owned by an ordinary user' }
    if (Test-Path -LiteralPath (Join-Path $dir 'measure-status.txt')) { throw 'nothing may be written into a folder that is not safe' }
    Write-RefusalNote (Join-Path $dir 'missing') 'OUTDIR_NOT_SAFE: x' { param($f) $null }
    if (Test-Path -LiteralPath (Join-Path $dir 'missing')) { throw 'a folder that does not exist must not be created by the refusal note' }
    Write-RefusalNote $dir 'OUTDIR_NOT_SAFE: the folder already exists' { param($f) $null }
    $note = Get-Content -Raw -LiteralPath (Join-Path $dir 'measure-status.txt')
    if ($note -notmatch ' FAILED: OUTDIR_NOT_SAFE: the folder already exists') { throw "the note must say FAILED and why, got: $note" }
} finally { Remove-Item -LiteralPath $dir -Recurse -Force -ErrorAction SilentlyContinue }
Write-Host 'PASS: a refused folder leaves its reason for the launcher, only where that is safe.'

# Through the script, on Windows: a results folder that already exists is refused as OUTDIR_NOT_SAFE (before, the
# message of the folder helper came out bare, and nothing the launcher knows how to read).
if ($env:OS -eq 'Windows_NT') {
    $taken = Join-Path ([Environment]::GetFolderPath('CommonApplicationData')) ('VIctoryMeasure-test-' + [guid]::NewGuid().ToString('N'))
    try {
        New-Item -ItemType Directory -Path $taken -ErrorAction Stop | Out-Null
        $said = ''
        try { & (Join-Path $PSScriptRoot 'measure.ps1') -OutDir $taken } catch { $said = $_.Exception.Message }
        if ($said -notmatch '^OUTDIR_NOT_SAFE: .*already exists') { throw "an existing results folder must be refused as OUTDIR_NOT_SAFE, got: $said" }
        if (Test-Path -LiteralPath (Join-Path $taken 'measure-status.txt')) { throw 'a folder owned by an ordinary user must get no note from the elevated recorder' }
        Write-Host 'PASS: an existing results folder is refused as OUTDIR_NOT_SAFE.'
    } finally { Remove-Item -LiteralPath $taken -Recurse -Force -ErrorAction SilentlyContinue }
}
