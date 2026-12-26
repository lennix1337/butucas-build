# Offline tests for scripts/self-update.ps1 using a loopback HttpListener and an ephemeral RSA key.
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem

$script:UpdaterScript = Join-Path $PSScriptRoot 'self-update.ps1'

function Get-FreeLoopbackPort {
    $listener = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 0)
    $listener.Start()
    try { return ([Net.IPEndPoint]$listener.LocalEndpoint).Port }
    finally { $listener.Stop() }
}

function Start-MockServer([int]$Port, [hashtable]$Routes) {
    $prefix = "http://127.0.0.1:$Port/"
    $listener = [Net.HttpListener]::new()
    $listener.Prefixes.Add($prefix)
    $listener.Start()

    $rs = [runspacefactory]::CreateRunspace()
    $rs.Open()
    $rs.SessionStateProxy.SetVariable('Listener', $listener)
    $rs.SessionStateProxy.SetVariable('Routes', $Routes)

    $ps = [powershell]::Create()
    $ps.Runspace = $rs
    [void]$ps.AddScript({
        while ($Listener.IsListening) {
            $ctx = $null
            try { $ctx = $Listener.GetContext() } catch { break }
            try {
                $path = $ctx.Request.Url.AbsolutePath
                $entry = $Routes[$path]
                if ($null -eq $entry) {
                    $ctx.Response.StatusCode = 404
                    $ctx.Response.OutputStream.Close()
                    continue
                }
                $bytes = [byte[]]$entry.Bytes
                $ctx.Response.StatusCode = 200
                $ctx.Response.ContentType = if ($entry.ContentType) { $entry.ContentType } else { 'application/octet-stream' }
                $ctx.Response.ContentLength64 = $bytes.Length
                if ($ctx.Request.HttpMethod -ne 'HEAD' -and $bytes.Length -gt 0) {
                    $ctx.Response.OutputStream.Write($bytes, 0, $bytes.Length)
                }
                $ctx.Response.OutputStream.Close()
            } catch {
                try { $ctx.Response.StatusCode = 500; $ctx.Response.OutputStream.Close() } catch { }
            }
        }
    })
    $handle = $ps.BeginInvoke()
    [pscustomobject]@{
        BaseUrl  = $prefix.TrimEnd('/')
        Listener = $listener
        PowerShell = $ps
        Handle   = $handle
        Runspace = $rs
    }
}

function Stop-MockServer($Server) {
    if ($null -eq $Server) { return }
    try { $Server.Listener.Stop() } catch { }
    try { $Server.Listener.Close() } catch { }
    try { [void]$Server.PowerShell.EndInvoke($Server.Handle) } catch { }
    try { $Server.PowerShell.Dispose() } catch { }
    try { $Server.Runspace.Close() } catch { }
    try { $Server.Runspace.Dispose() } catch { }
}

function Get-Sha256Hex([byte[]]$Bytes) {
    $sha = [Security.Cryptography.SHA256]::Create()
    try { return ([BitConverter]::ToString($sha.ComputeHash($Bytes)) -replace '-', '').ToLowerInvariant() }
    finally { $sha.Dispose() }
}

function New-UpdateZip([string]$TopName, [string]$ExeText, [string]$PrebuiltText) {
    $ms = [IO.MemoryStream]::new()
    $zip = [IO.Compression.ZipArchive]::new($ms, [IO.Compression.ZipArchiveMode]::Create, $true)
    try {
        $entries = [ordered]@{
            "$TopName/target/release/victory.exe" = $ExeText
            "$TopName/target/release/PREBUILT"    = $PrebuiltText
            "$TopName/local.cmd"                  = 'overwritten-local-cmd'
            "$TopName/nvidia-sdk/sentinel.txt"    = 'overwritten-sdk-sentinel'
            "$TopName/readme-update.txt"          = 'updated-extra-file'
        }
        foreach ($kv in $entries.GetEnumerator()) {
            $e = $zip.CreateEntry($kv.Key)
            $s = $e.Open()
            try {
                $b = [Text.Encoding]::UTF8.GetBytes($kv.Value)
                $s.Write($b, 0, $b.Length)
            } finally { $s.Dispose() }
        }
    } finally { $zip.Dispose() }
    return , $ms.ToArray()
}

function New-InstallRoot([string]$Parent, [string]$PubKeyXml) {
    $root = Join-Path $Parent ([guid]::NewGuid().ToString('N'))
    [void](New-Item -ItemType Directory -Force (Join-Path $root 'target\release'))
    [void](New-Item -ItemType Directory -Force (Join-Path $root 'nvidia-sdk'))
    [void](New-Item -ItemType Directory -Force (Join-Path $root 'scripts'))
    [IO.File]::WriteAllText((Join-Path $root 'target\release\victory.exe'), 'old-exe')
    [IO.File]::WriteAllText((Join-Path $root 'target\release\PREBUILT'), 'v1.0.0')
    [IO.File]::WriteAllText((Join-Path $root 'local.cmd'), 'original-local-cmd')
    [IO.File]::WriteAllText((Join-Path $root 'nvidia-sdk\sentinel.txt'), 'original-sdk-sentinel')
    if ($PubKeyXml) {
        [IO.File]::WriteAllText((Join-Path $root 'scripts\release-key.pub.xml'), $PubKeyXml)
    }
    return $root
}

function Invoke-Updater([string]$Root, [string]$ApiUrl, [string]$Tag = '') {
    $prevApi = $env:VICTORY_RELEASE_API
    $prevLang = $env:VICTORY_PANEL_LANG
    try {
        $env:VICTORY_RELEASE_API = $ApiUrl
        $env:VICTORY_PANEL_LANG = 'en'
        $argList = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $script:UpdaterScript, '-Root', $Root, '-NoRestart')
        if ($Tag) { $argList += @('-Tag', $Tag) }
        $output = ("" | & powershell.exe @argList 2>&1) -join "`n"
        return [pscustomobject]@{ ExitCode = $LASTEXITCODE; Output = $output }
    } finally {
        if ($null -eq $prevApi) { Remove-Item Env:VICTORY_RELEASE_API -ErrorAction SilentlyContinue } else { $env:VICTORY_RELEASE_API = $prevApi }
        if ($null -eq $prevLang) { Remove-Item Env:VICTORY_PANEL_LANG -ErrorAction SilentlyContinue } else { $env:VICTORY_PANEL_LANG = $prevLang }
    }
}

$tmp = Join-Path ([IO.Path]::GetTempPath()) ('vsu-test-' + [guid]::NewGuid().ToString('N'))
[void](New-Item -ItemType Directory -Force $tmp)
$rsa = New-Object Security.Cryptography.RSACryptoServiceProvider 2048
$pubXml = $rsa.ToXmlString($false)
$sha256Oid = [Security.Cryptography.CryptoConfig]::MapNameToOID('SHA256')
$routes = [hashtable]::Synchronized(@{})
$server = $null
try {
    $port = Get-FreeLoopbackPort
    $server = Start-MockServer -Port $port -Routes $routes
    $base = $server.BaseUrl
    $tag = 'v2.0.0'
    $name = "butucas-build-$tag-windows-x64"
    $zipBytes = New-UpdateZip -TopName $name -ExeText 'new-exe' -PrebuiltText $tag
    $goodSha = Get-Sha256Hex $zipBytes
    $goodSig = $rsa.SignData($zipBytes, $sha256Oid)
    $badSig = [byte[]]$goodSig.Clone()
    $badSig[0] = $badSig[0] -bxor 0xFF

    $setRelease = {
        param([string]$RelTag, [string]$RelName, [byte[]]$Zip, [string]$ShaText, [object]$SigBytes, [string]$AssetBase = $base)
        $routes.Clear()
        $routes["/$RelName.zip"] = @{ Bytes = $Zip; ContentType = 'application/zip' }
        $routes["/$RelName.zip.sha256"] = @{ Bytes = [Text.Encoding]::UTF8.GetBytes($ShaText); ContentType = 'text/plain' }
        $assets = @(
            @{ name = "$RelName.zip"; size = $Zip.Length; browser_download_url = "$AssetBase/$RelName.zip" },
            @{ name = "$RelName.zip.sha256"; size = $ShaText.Length; browser_download_url = "$AssetBase/$RelName.zip.sha256" }
        )
        if ($null -ne $SigBytes) {
            $routes["/$RelName.zip.sig"] = @{ Bytes = $SigBytes; ContentType = 'application/octet-stream' }
            $assets += @{ name = "$RelName.zip.sig"; size = $SigBytes.Length; browser_download_url = "$AssetBase/$RelName.zip.sig" }
        }
        $json = @{ tag_name = $RelTag; assets = $assets } | ConvertTo-Json -Depth 5 -Compress
        $routes['/release'] = @{ Bytes = [Text.Encoding]::UTF8.GetBytes($json); ContentType = 'application/json' }
    }

    # 1. Valid update with matching SHA-256 and valid RSA signature.
    & $setRelease $tag $name $zipBytes "$goodSha  $name.zip`n" $goodSig
    $root1 = New-InstallRoot $tmp $pubXml
    $r1 = Invoke-Updater $root1 "$base/release"
    if ($r1.ExitCode -ne 0) { throw "valid update failed (exit $($r1.ExitCode)): $($r1.Output)" }
    if ((Get-Content -Raw (Join-Path $root1 'target\release\victory.exe')).Trim() -ne 'new-exe') { throw 'victory.exe was not replaced' }
    if ((Get-Content -Raw (Join-Path $root1 'target\release\victory.prev.exe')).Trim() -ne 'old-exe') { throw 'victory.prev.exe was not saved' }
    if ((Get-Content -Raw (Join-Path $root1 'target\release\PREBUILT')).Trim() -ne $tag) { throw 'PREBUILT was not updated' }
    if ((Get-Content -Raw (Join-Path $root1 'local.cmd')).Trim() -ne 'original-local-cmd') { throw 'local.cmd was overwritten' }
    if ((Get-Content -Raw (Join-Path $root1 'nvidia-sdk\sentinel.txt')).Trim() -ne 'original-sdk-sentinel') { throw 'nvidia-sdk was overwritten' }
    if ((Get-Content -Raw (Join-Path $root1 'readme-update.txt')).Trim() -ne 'updated-extra-file') { throw 'extra file was not copied' }
    Write-Host 'PASS: valid update verifies SHA-256/RSA signature, saves rollback copy, updates PREBUILT, preserves local.cmd and nvidia-sdk.'

    # 2. Bad SHA-256 fails without modifying the install.
    $badSha = '0' * 64
    & $setRelease $tag $name $zipBytes "$badSha  $name.zip`n" $goodSig
    $root2 = New-InstallRoot $tmp $pubXml
    $r2 = Invoke-Updater $root2 "$base/release"
    if ($r2.ExitCode -eq 0) { throw 'bad SHA-256 must fail' }
    if ($r2.Output -notmatch 'SHA-256') { throw "unexpected error for bad SHA-256: $($r2.Output)" }
    if ((Get-Content -Raw (Join-Path $root2 'target\release\victory.exe')).Trim() -ne 'old-exe') { throw 'bad SHA-256 modified victory.exe' }
    if ((Get-Content -Raw (Join-Path $root2 'target\release\PREBUILT')).Trim() -ne 'v1.0.0') { throw 'bad SHA-256 modified PREBUILT' }
    Write-Host 'PASS: bad SHA-256 is rejected without modifying install.'

    # 3. Missing signature fails when release-key.pub.xml is present.
    & $setRelease $tag $name $zipBytes "$goodSha  $name.zip`n" $null
    $root3 = New-InstallRoot $tmp $pubXml
    $r3 = Invoke-Updater $root3 "$base/release"
    if ($r3.ExitCode -eq 0) { throw 'missing signature must fail when public key is present' }
    if ($r3.Output -notmatch 'not signed|assinatura') { throw "unexpected error for missing signature: $($r3.Output)" }
    if ((Get-Content -Raw (Join-Path $root3 'target\release\victory.exe')).Trim() -ne 'old-exe') { throw 'missing signature modified victory.exe' }
    Write-Host 'PASS: missing signature is rejected when release key is present.'

    # 4. Invalid signature fails when release-key.pub.xml is present.
    & $setRelease $tag $name $zipBytes "$goodSha  $name.zip`n" $badSig
    $root4 = New-InstallRoot $tmp $pubXml
    $r4 = Invoke-Updater $root4 "$base/release"
    if ($r4.ExitCode -eq 0) { throw 'invalid signature must fail when public key is present' }
    if ($r4.Output -notmatch 'signature|assinatura') { throw "unexpected error for invalid signature: $($r4.Output)" }
    if ((Get-Content -Raw (Join-Path $root4 'target\release\victory.exe')).Trim() -ne 'old-exe') { throw 'invalid signature modified victory.exe' }
    Write-Host 'PASS: invalid signature is rejected when release key is present.'

    # 5. Traversal and malformed tags are rejected (both CLI -Tag and release JSON tag_name).
    $root5 = New-InstallRoot $tmp $pubXml
    foreach ($badTag in '../evil', 'v1..2', '.hidden', 'trailing.') {
        $rTag = Invoke-Updater $root5 "$base/release" -Tag $badTag
        if ($rTag.ExitCode -eq 0) { throw "bad -Tag '$badTag' must fail" }
        if ($rTag.Output -notmatch 'Invalid release tag|Tag de versão inválida') { throw "unexpected error for bad tag '$badTag': $($rTag.Output)" }
        & $setRelease $badTag $name $zipBytes "$goodSha  $name.zip`n" $goodSig
        $rRelTag = Invoke-Updater $root5 "$base/release"
        if ($rRelTag.ExitCode -eq 0) { throw "bad release tag_name '$badTag' must fail" }
        if ($rRelTag.Output -notmatch 'Invalid release tag|Tag de versão inválida') { throw "unexpected error for bad release tag_name '$badTag': $($rRelTag.Output)" }
    }
    Write-Host 'PASS: traversal and dot-edge release tags are rejected.'

    # 6. Zip-slip archive entry escaping the temp extraction directory is rejected.
    $slipMs = [IO.MemoryStream]::new()
    $slipZip = [IO.Compression.ZipArchive]::new($slipMs, [IO.Compression.ZipArchiveMode]::Create, $true)
    try {
        $e1 = $slipZip.CreateEntry("$name/target/release/victory.exe")
        $s1 = $e1.Open(); try { $b1 = [Text.Encoding]::UTF8.GetBytes('new-exe'); $s1.Write($b1, 0, $b1.Length) } finally { $s1.Dispose() }
        $e2 = $slipZip.CreateEntry('../../evil-escape.txt')
        $s2 = $e2.Open(); try { $b2 = [Text.Encoding]::UTF8.GetBytes('escaped'); $s2.Write($b2, 0, $b2.Length) } finally { $s2.Dispose() }
    } finally { $slipZip.Dispose() }
    $slipBytes = $slipMs.ToArray()
    $slipSha = Get-Sha256Hex $slipBytes
    $slipSig = $rsa.SignData($slipBytes, $sha256Oid)
    & $setRelease $tag $name $slipBytes "$slipSha  $name.zip`n" $slipSig
    $root6 = New-InstallRoot $tmp $pubXml
    $r6 = Invoke-Updater $root6 "$base/release"
    if ($r6.ExitCode -eq 0) { throw 'zip-slip archive must fail' }
    if ($r6.Output -notmatch 'escapes target directory|fora da pasta de destino') { throw "unexpected error for zip-slip archive: $($r6.Output)" }
    if ((Get-Content -Raw (Join-Path $root6 'target\release\victory.exe')).Trim() -ne 'old-exe') { throw 'zip-slip archive modified victory.exe' }
    Write-Host 'PASS: zip-slip archive entry is rejected before extraction.'

    # 7. Non-HTTPS non-loopback URLs are rejected for both API and release assets.
    $root7 = New-InstallRoot $tmp $pubXml
    $r7a = Invoke-Updater $root7 'http://example.invalid/releases/latest'
    if ($r7a.ExitCode -eq 0) { throw 'non-HTTPS non-loopback API URL must fail' }
    if ($r7a.Output -notmatch 'HTTPS required|exige HTTPS') { throw "unexpected error for non-HTTPS API URL: $($r7a.Output)" }
    & $setRelease $tag $name $zipBytes "$goodSha  $name.zip`n" $goodSig -AssetBase 'http://example.invalid'
    $r7b = Invoke-Updater $root7 "$base/release"
    if ($r7b.ExitCode -eq 0) { throw 'non-HTTPS non-loopback asset URL must fail' }
    if ($r7b.Output -notmatch 'HTTPS required|exige HTTPS') { throw "unexpected error for non-HTTPS asset URL: $($r7b.Output)" }
    Write-Host 'PASS: non-HTTPS non-loopback API and asset URLs are rejected.'
} finally {
    Stop-MockServer $server
    $rsa.Dispose()
    Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue
}
