# Fetch the official Intel XeSS SDK 3.0.2 runtime, without checking vendor DLLs into Git.
param([string]$Destination = (Join-Path $PSScriptRoot '../../third_party/xess'))
$ErrorActionPreference = 'Stop'
$Destination = [IO.Path]::GetFullPath($Destination)
$bin = Join-Path $Destination 'bin'
$base = 'https://raw.githubusercontent.com/intel/xess/v3.0.2'
New-Item -ItemType Directory -Path $bin -Force | Out-Null
$versions = @{ 'libxess_fg.dll' = '1.3.1.78'; 'libxell.dll' = '1.3.2.10'; 'libxess.dll' = '2.0.2.68' }
# Exact SHA256 of the Intel-published SDK v3.0.2 DLLs, independently
# checked against the release tag and pinned in the runtime loaders.
$hashes = @{
    'libxess_fg.dll' = -join @('EC5E0C65','E075570C','6EDE7261','8BB666D0','BE0C2E10','B2EA9762','C0FE8CB8','E375AB27')
    'libxell.dll' = -join @('D2030DCD','694FDA8F','2EC7E044','B13E6DB8','F0B56D4B','A9113A5E','FAD334E3','F3DED8C7')
    'libxess.dll' = -join @('251659DD','84A3E84D','E67C886A','4186E01F','3ECA49B0','0641906F','E38BB6B8','07E5D5B7')
}
foreach ($name in $versions.Keys) {
    $file = Join-Path $bin $name
    $part = "$file.download.dll"
    $valid = {
        param($path, $version, $hash)
        if (!(Test-Path -LiteralPath $path -PathType Leaf)) { return $false }
        $signature = Get-AuthenticodeSignature -LiteralPath $path
        $signature.Status -eq 'Valid' -and $signature.SignerCertificate.Subject -match 'CN=Intel Corporation(?:,|$)' -and
            (Get-Item -LiteralPath $path).VersionInfo.FileVersion -eq $version -and
            (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash -eq $hash
    }
    if (!(& $valid $file $versions[$name] $hashes[$name])) {
        Invoke-WebRequest -Uri "$base/bin/$name" -OutFile $part
        if (!(& $valid $part $versions[$name] $hashes[$name])) { throw "Unexpected signature, version or SHA256 for $name" }
        Move-Item -LiteralPath $part -Destination $file -Force
    }
}
foreach ($name in @('LICENSE.txt','third-party-programs.txt')) {
    Invoke-WebRequest -Uri "$base/$name" -OutFile (Join-Path $Destination $name)
}
Set-Content -LiteralPath (Join-Path $Destination 'TAG') -Value 'v3.0.2' -Encoding ascii
Write-Host "Intel XeSS SDK 3.0.2 runtime: $bin"
