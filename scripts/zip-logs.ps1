# Local support archive: only bounded text files, with the panel's path masking.
param(
    [Parameter(Mandatory=$true)][string]$LogPath,
    [string]$CacheDir = $env:VICTORY_CACHE_DIR,
    [string]$OutputDir = (Join-Path $env:LOCALAPPDATA 'victory\logs')
)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot
function T([string]$p, [string]$e) { $e }
. (Join-Path $PSScriptRoot 'folders.ps1')
Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
if (-not (Test-Path -LiteralPath $LogPath -PathType Leaf)) { throw 'Run log not found.' }
[void](New-Item -ItemType Directory -Force -Path $OutputDir)
$dest = Join-Path $OutputDir ('support-' + [datetime]::UtcNow.ToString('yyyyMMdd-HHmmss') + '-' + [guid]::NewGuid().ToString('N').Substring(0,8) + '.zip')
$temp = $dest + '.tmp'
$zip = [IO.Compression.ZipFile]::Open($temp, [IO.Compression.ZipArchiveMode]::Create)
try {
    function Add-Text([string]$path, [string]$name, [long]$maxBytes = 8MB) {
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { return }
        $file = Get-Item -LiteralPath $path
        if (($file.Attributes -band [IO.FileAttributes]::ReparsePoint) -or $file.Length -gt $maxBytes) { return }
        # Never copy compiled blobs, dumps, screenshots, or arbitrary folders.
        $text = [IO.File]::ReadAllText($file.FullName)
        $entry = $zip.CreateEntry($name, [IO.Compression.CompressionLevel]::Optimal)
        $writer = New-Object IO.StreamWriter($entry.Open(), (New-Object Text.UTF8Encoding $false))
        try { $writer.Write((Mask $text)) } finally { $writer.Dispose() }
    }
    Add-Text $LogPath 'run.log' 64MB
    if ($CacheDir) {
        foreach ($name in 'static-samplers.txt', 'quad-pipelines.txt', 'drawn-pipelines.txt', 'early-pipelines.txt', 'slow-pipelines.txt', 'heavy-pipelines.txt', 'warm-bad.txt', 'preloaded.txt') {
            Add-Text (Join-Path (Join-Path $CacheDir 'pipelines') $name) ('cache/pipelines/' + $name)
        }
    }
    Add-Text (Join-Path $root 'BUILD.txt') 'BUILD.txt'
    Add-Text (Join-Path $root 'target\release\PREBUILT') 'PREBUILT.txt'
} catch {
    $zip.Dispose()
    Remove-Item -LiteralPath $temp -Force -ErrorAction SilentlyContinue
    throw
} finally { $zip.Dispose() }
Move-Item -LiteralPath $temp -Destination $dest
Write-Output $dest
