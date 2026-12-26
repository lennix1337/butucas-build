# Offline tests for scripts/get-nvidia-sdks.ps1 Get-FromZip over loopback HTTP Range requests.
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression

$tokens = $null
$errors = $null
$sdkScript = Join-Path $PSScriptRoot 'get-nvidia-sdks.ps1'
$ast = [System.Management.Automation.Language.Parser]::ParseFile($sdkScript, [ref]$tokens, [ref]$errors)
if ($errors.Count) { throw ($errors -join "`n") }
foreach ($fnName in 'Get-Range', 'Get-FromZip') {
    $fn = $ast.Find({ param($node) $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq $fnName }, $true)
    if (-not $fn) { throw "$fnName not found in $sdkScript" }
    . ([scriptblock]::Create($fn.Extent.Text))
}

function Get-FreeLoopbackPort {
    $listener = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 0)
    $listener.Start()
    try { return ([Net.IPEndPoint]$listener.LocalEndpoint).Port }
    finally { $listener.Stop() }
}

function Start-RangeServer([int]$Port, [hashtable]$Files) {
    $prefix = "http://127.0.0.1:$Port/"
    $listener = [Net.HttpListener]::new()
    $listener.Prefixes.Add($prefix)
    $listener.Start()

    $rs = [runspacefactory]::CreateRunspace()
    $rs.Open()
    $rs.SessionStateProxy.SetVariable('Listener', $listener)
    $rs.SessionStateProxy.SetVariable('Files', $Files)

    $ps = [powershell]::Create()
    $ps.Runspace = $rs
    [void]$ps.AddScript({
        while ($Listener.IsListening) {
            $ctx = $null
            try { $ctx = $Listener.GetContext() } catch { break }
            try {
                $data = [byte[]]$Files[$ctx.Request.Url.AbsolutePath]
                if ($null -eq $data) {
                    $ctx.Response.StatusCode = 404
                    $ctx.Response.OutputStream.Close()
                    continue
                }
                if ($ctx.Request.HttpMethod -eq 'HEAD') {
                    $ctx.Response.StatusCode = 200
                    $ctx.Response.ContentLength64 = $data.Length
                    $ctx.Response.AddHeader('Accept-Ranges', 'bytes')
                    $ctx.Response.OutputStream.Close()
                    continue
                }
                $range = $ctx.Request.Headers['Range']
                if ($range -and $range -match '^bytes=(\d+)-(\d*)$') {
                    $start = [int64]$Matches[1]
                    $end = if ($Matches[2]) { [Math]::Min([int64]$Matches[2], $data.Length - 1) } else { $data.Length - 1 }
                    if ($start -gt $end -or $start -ge $data.Length) {
                        $ctx.Response.StatusCode = 416
                        $ctx.Response.OutputStream.Close()
                        continue
                    }
                    $len = [int]($end - $start + 1)
                    $ctx.Response.StatusCode = 206
                    $ctx.Response.AddHeader('Content-Range', "bytes $start-$end/$($data.Length)")
                    $ctx.Response.ContentLength64 = $len
                    $ctx.Response.OutputStream.Write($data, [int]$start, $len)
                    $ctx.Response.OutputStream.Close()
                    continue
                }
                $ctx.Response.StatusCode = 200
                $ctx.Response.ContentLength64 = $data.Length
                $ctx.Response.OutputStream.Write($data, 0, $data.Length)
                $ctx.Response.OutputStream.Close()
            } catch {
                try { $ctx.Response.StatusCode = 500; $ctx.Response.OutputStream.Close() } catch { }
            }
        }
    })
    $handle = $ps.BeginInvoke()
    [pscustomobject]@{
        BaseUrl    = $prefix.TrimEnd('/')
        Listener   = $listener
        PowerShell = $ps
        Handle     = $handle
        Runspace   = $rs
    }
}

function Stop-RangeServer($Server) {
    if ($null -eq $Server) { return }
    try { $Server.Listener.Stop() } catch { }
    try { $Server.Listener.Close() } catch { }
    try { [void]$Server.PowerShell.EndInvoke($Server.Handle) } catch { }
    try { $Server.PowerShell.Dispose() } catch { }
    try { $Server.Runspace.Close() } catch { }
    try { $Server.Runspace.Dispose() } catch { }
}

function New-SyntheticZip([IO.Compression.CompressionLevel]$Level, [hashtable]$Entries) {
    $ms = [IO.MemoryStream]::new()
    $zip = [IO.Compression.ZipArchive]::new($ms, [IO.Compression.ZipArchiveMode]::Create, $true)
    try {
        foreach ($kv in $Entries.GetEnumerator()) {
            $e = $zip.CreateEntry($kv.Key, $Level)
            $s = $e.Open()
            try {
                $b = [byte[]]$kv.Value
                $s.Write($b, 0, $b.Length)
            } finally { $s.Dispose() }
        }
    } finally { $zip.Dispose() }
    return , $ms.ToArray()
}

$tmp = Join-Path ([IO.Path]::GetTempPath()) ('vgn-test-' + [guid]::NewGuid().ToString('N'))
[void](New-Item -ItemType Directory -Force $tmp)
$files = [hashtable]::Synchronized(@{})
$server = $null
try {
    # Plain non-MZ bytes (repeated pattern compresses well under deflate).
    $dllBytes = [Text.Encoding]::UTF8.GetBytes(('synthetic-sdk-payload-' * 128))
    $licBytes = [Text.Encoding]::UTF8.GetBytes("synthetic-license-line-1`nsynthetic-license-line-2`n")
    $entries = [ordered]@{
        'sdk-top/bin/x64/sample.dll' = $dllBytes
        'sdk-top/license.txt'        = $licBytes
    }
    $storeZip = New-SyntheticZip -Level ([IO.Compression.CompressionLevel]::NoCompression) -Entries $entries
    $deflateZip = New-SyntheticZip -Level ([IO.Compression.CompressionLevel]::Optimal) -Entries $entries
    $files['/store.zip'] = $storeZip
    $files['/deflate.zip'] = $deflateZip
    $files['/bad.zip'] = [Text.Encoding]::UTF8.GetBytes('not-a-zip-archive-at-all-truncated-bytes')

    $port = Get-FreeLoopbackPort
    $server = Start-RangeServer -Port $port -Files $files
    $want = '(^|/)bin/x64/sample\.dll$|^([^/]+/)?license\.txt$'

    foreach ($case in @(@{ name = 'store'; path = '/store.zip' }, @{ name = 'deflate'; path = '/deflate.zip' })) {
        $outDir = Join-Path $tmp $case.name
        $count = Get-FromZip "$($server.BaseUrl)$($case.path)" $want $outDir
        if ($count -ne 2) { throw "$($case.name): expected 2 extracted files, got $count" }
        $gotDll = [IO.File]::ReadAllBytes((Join-Path $outDir 'bin\x64\sample.dll'))
        $gotLic = [IO.File]::ReadAllBytes((Join-Path $outDir 'license.txt'))
        if (Compare-Object $dllBytes $gotDll) { throw "$($case.name): sample.dll bytes mismatch" }
        if (Compare-Object $licBytes $gotLic) { throw "$($case.name): license.txt bytes mismatch" }
        Write-Host "PASS: Get-FromZip extracted $($case.name) zip entries bit-for-bit."
    }

    # Truncated / non-zip bytes must throw 'no zip directory found'.
    $badOut = Join-Path $tmp 'bad'
    $threw = $false
    try { [void](Get-FromZip "$($server.BaseUrl)/bad.zip" $want $badOut) }
    catch {
        if ($_.Exception.Message -match 'no zip directory found') { $threw = $true }
        else { throw "unexpected error for non-zip input: $($_.Exception.Message)" }
    }
    if (-not $threw) { throw 'non-zip input must throw no zip directory found' }
    Write-Host 'PASS: Get-FromZip rejects non-zip/truncated bytes with no zip directory found.'
} finally {
    Stop-RangeServer $server
    Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue
}
