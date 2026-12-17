$ErrorActionPreference = 'Stop'
$temp = Join-Path ([IO.Path]::GetTempPath()) ('victory-zip-test-' + [guid]::NewGuid())
$originalProfile = $env:USERPROFILE
$originalUser = $env:USERNAME
try {
    $env:USERPROFILE = 'D:\Profiles\Sample User'
    $env:USERNAME = 'unrelated-test-account'
    [void](New-Item -ItemType Directory -Path "$temp\cache\pipelines", "$temp\out" -Force)
    $log = "$temp\last.log"
    [IO.File]::WriteAllText($log, 'd:/profiles/sample user/cache D:\\Profiles\\Sample User\\data D:\Profiles\Sample User2')
    [IO.File]::WriteAllText("$temp\cache\pipelines\early-pipelines.txt", 'example note')
    [IO.File]::WriteAllBytes("$temp\cache\pipelines\compiled.bin", [byte[]](0, 1, 2))
    $archive = & (Join-Path $PSScriptRoot 'zip-logs.ps1') -LogPath $log -CacheDir "$temp\cache" -OutputDir "$temp\out"
    $zip = [IO.Compression.ZipFile]::OpenRead($archive)
    try {
        $reader = New-Object IO.StreamReader($zip.GetEntry('run.log').Open())
        try { $text = $reader.ReadToEnd() } finally { $reader.Dispose() }
        if ($text -ne '%USERPROFILE%/cache %USERPROFILE%\\data D:\Profiles\Sample User2') { throw "Unexpected path masking: $text" }
        if (-not $zip.GetEntry('cache/pipelines/early-pipelines.txt')) { throw 'Missing pipeline note' }
        if ($zip.Entries | Where-Object { $_.FullName -like '*.bin' }) { throw 'Binary cache copied' }
    } finally { $zip.Dispose() }
    'Support archive regression passed'
} finally {
    $env:USERPROFILE = $originalProfile
    $env:USERNAME = $originalUser
    if (Test-Path -LiteralPath $temp) { Remove-Item -LiteralPath $temp -Recurse -Force }
}
