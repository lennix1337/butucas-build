# The graphics card's generation and what DLSS frame generation it can be offered. Dot-sourced by panel.ps1,
# setup.ps1 and get-nvidia-sdks.ps1. The ranges are gpu-arch.txt's; the rules are those of
# crates\victory-policy\src\gpu.rs.
$script:GpuArchTable = @(Get-Content -LiteralPath (Join-Path $PSScriptRoot 'gpu-arch.txt') | Where-Object { $_ -match '^\s*[a-z]' } | ForEach-Object {
    $f = -split $_
    , @($f[0], [Convert]::ToInt32($f[1], 16), [Convert]::ToInt32($f[2], 16))
})
# 'turing', 'ampere', 'ada', 'blackwell' or 'other', from a PnP id such as PCI\VEN_10DE&DEV_2783&SUBSYS_...
function Get-GpuArch([string]$PnpId) {
    if ($PnpId -notmatch 'VEN_10DE&DEV_([0-9A-Fa-f]{4})') { return 'other' }
    $id = [Convert]::ToInt32($Matches[1], 16)
    foreach ($r in $script:GpuArchTable) { if ($id -ge $r[1] -and $id -le $r[2]) { return $r[0] } }
    'other'
}
# Where get-nvidia-sdks.ps1 puts the MFG Unlocker (RTX 30 and 20 only).
function Get-MfgUnlockerPath { Join-Path $env:LOCALAPPDATA 'victory\mfg-unlocker\MFGUnlocker.dll' }
# VICTORY_MFG_UNLOCK and VICTORY_MFG_UNLOCKER_DLL as the game would get them: what the F1 menu's file says (it is
# applied over the rest at every start), else the environment's, else local.cmd's.
function Get-MfgOutside([string]$Name) {
    if (Get-Command Local-Get -ErrorAction SilentlyContinue) { return (Local-Get $Name) }
    $v = [Environment]::GetEnvironmentVariable($Name)
    if ($v) { return $v }
    $local = Join-Path $PSScriptRoot '..\local.cmd'
    if (Test-Path -LiteralPath $local) {
        $said = [regex]::Match([IO.File]::ReadAllText($local), '(?im)^(?!\s*@?rem\s).*set\s+"' + $Name + '=([^"]*)"')
        if ($said.Success) { return $said.Groups[1].Value }
    }
}
function Get-MfgSetting([string]$Name) {
    $menu = Get-MfgOutside 'VICTORY_MENU_FILE'
    if (-not $menu -and $env:LOCALAPPDATA) { $menu = Join-Path $env:LOCALAPPDATA 'victory\victory-settings.txt' }
    if ($menu -and (Test-Path -LiteralPath $menu)) {
        $said = @(Get-Content -LiteralPath $menu | Where-Object { $_ -match ('^\s*' + $Name + '\s*=') })
        # An empty value there unsets it, as in Play-VIctory.cmd.
        if ($said.Count) { return (($said[-1] -split '=', 2)[1]).Trim() }
    }
    Get-MfgOutside $Name
}
# Whether that file is the pinned release's MFGUnlocker.dll; any other counts as not there. SHA-256 of dashdogy's
# own release file (not the title's), in parts for the asset policy. The layer checks it again before loading.
function Test-MfgUnlockerFile([string]$File) {
    $hash = -join @('ae31d1d4','0ad47c01','7e7a61c9','4b40ee82','8475ebc5','44bf4a84','711c70b7','fa46db7c')
    (Test-Path -LiteralPath $File) -and (Get-FileHash -LiteralPath $File -Algorithm SHA256).Hash -eq $hash
}
function Get-MfgUnlock { Get-MfgSetting 'VICTORY_MFG_UNLOCK' }
# A no to the unlocker (get-nvidia-sdks.ps1 and `victory` keep and read the same file).
function Get-MfgDeclinedPath { Join-Path $env:LOCALAPPDATA 'victory\nvidia-sdk\unlocker-declined' }
function Set-MfgDeclined {
    $file = Get-MfgDeclinedPath
    New-Item -ItemType Directory -Force (Split-Path $file) | Out-Null
    Set-Content -LiteralPath $file -Value 'the player said no; -Unlocker fetches it'
}
# The factors above 2 picked since the unlock exists, one a line; a saved one that is not among them is older
# (crates\victory-gpu\src\mfg.rs).
function Get-MfgChosenPath { Join-Path $env:LOCALAPPDATA 'victory\mfg-chosen' }
function Set-MfgChosen([string]$Factor) {
    if ($Factor -notmatch '^[3-6]$' -or (Test-MfgChosen $Factor)) { return }
    $file = Get-MfgChosenPath
    New-Item -ItemType Directory -Force (Split-Path $file) | Out-Null
    Add-Content -LiteralPath $file -Value $Factor
}
function Test-MfgChosen([string]$Factor) {
    $file = Get-MfgChosenPath
    (Test-Path -LiteralPath $file) -and @(Get-Content -LiteralPath $file | Where-Object { $_.Trim() -eq $Factor }).Count -gt 0
}
# Why the card is held at 2x, from the layer's last run, or ''.
function Get-MfgHeld([string]$PnpId) {
    $file = Join-Path $env:LOCALAPPDATA 'victory\mfg.txt'
    if (-not (Test-Path -LiteralPath $file) -or $PnpId -notmatch 'DEV_([0-9A-Fa-f]{4})') { return '' }
    $device = $Matches[1].ToLowerInvariant()
    $said = @{}
    foreach ($line in Get-Content -LiteralPath $file) { $k, $v = $line -split '=', 2; if ($null -ne $v) { $said[$k] = $v } }
    $unlock = Get-MfgUnlock
    $mode = if ($unlock -in '0', '1') { $unlock } else { 'auto' }
    if ($said.device -ne $device -or $said.mode -ne $mode) { return '' }
    if ($said.most -eq '2' -or ($said.most -eq '0' -and $said.unlock -like 'external MFG Unlocker not loaded*')) { return $said.unlock }
    ''
}
# The highest DLSS frame generation factor to offer (0: none). $Reported: what the layer wrote after its last
# run on this card (%LOCALAPPDATA%\victory\mfg.txt), 0 without one.
function Get-MfgMost([string]$Arch, [bool]$UnlockOff, [bool]$UnlockerThere, [int]$Reported) {
    $most = switch ($Arch) {
        'blackwell' { 6 }
        'ada' { if ($UnlockOff) { 2 } else { 6 } }
        'ampere' { if (-not $UnlockOff -and $UnlockerThere) { 6 } else { 0 } }
        'turing' { if (-not $UnlockOff -and $UnlockerThere) { 6 } else { 0 } }
        default { 0 }
    }
    if ($most -ge 2 -and $Reported -ge 2) { $most = [Math]::Min($most, $Reported) }
    $most
}
# The factor the layer reported for this card and this setting of VICTORY_MFG_UNLOCK, or 0.
function Get-MfgReported([string]$PnpId) {
    $file = Join-Path $env:LOCALAPPDATA 'victory\mfg.txt'
    if (-not (Test-Path -LiteralPath $file) -or $PnpId -notmatch 'DEV_([0-9A-Fa-f]{4})') { return 0 }
    $device = $Matches[1].ToLowerInvariant()
    $said = @{}
    foreach ($line in Get-Content -LiteralPath $file) { $k, $v = $line -split '=', 2; if ($null -ne $v) { $said[$k] = $v } }
    $unlock = Get-MfgUnlock
    $mode = if ($unlock -in '0', '1') { $unlock } else { 'auto' }
    if ($said.device -ne $device -or $said.mode -ne $mode) { return 0 }
    [int]$said.most
}
# The card of that name ($script:cardPnp: adapter names to PnP ids): its generation and the highest factor.
function Get-FgCard([string]$Name) {
    $pnp = [string]$script:cardPnp[$Name]
    $arch = Get-GpuArch $pnp
    $own = Get-MfgSetting 'VICTORY_MFG_UNLOCKER_DLL'
    $there = if ($own) { Test-Path -LiteralPath $own } else { Test-Path -LiteralPath (Get-MfgUnlockerPath) }
    @{ arch = $arch; most = (Get-MfgMost $arch ((Get-MfgUnlock) -eq '0') $there (Get-MfgReported $pnp)); held = (Get-MfgHeld $pnp) }
}
# Whether a factor on a card of that generation is one NVIDIA does not offer.
function Test-FgUnofficial([string]$Arch, [string]$Factor) {
    if ($Factor -notmatch '^\d$') { return $false }
    ($Arch -eq 'ada' -and [int]$Factor -ge 3) -or ($Arch -in 'ampere', 'turing' -and [int]$Factor -ge 2)
}
