# Exercise the panel's problem selection without starting WPF or the game.
$ErrorActionPreference = 'Stop'
$tokens = $null
$errors = $null
$ast = [System.Management.Automation.Language.Parser]::ParseFile((Join-Path $PSScriptRoot 'panel.ps1'), [ref]$tokens, [ref]$errors)
if ($errors.Count) { throw ($errors -join "`n") }
$problem = $ast.Find({ param($node) $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq 'Get-Problem' }, $true)
if (-not $problem) { throw 'Get-Problem not found' }
. ([scriptblock]::Create($problem.Extent.Text))
function T($pt, $en) { $pt }
function Folder-Value($f) { 'synthetic' }
function Folder-Check($f, $path) { @{ ok = $script:folderOk; msg = 'missing game' } }
function Running { $false }
function Get-RamNote { $script:ramNote }
$script:Folders = @(@{ kind = 'game'; label = 'Game' })
$script:folderOk = $true
$script:ramNote = $null
$script:osOk = $true
$script:rtx = $true
$script:oldDriver = $false
$runner = Join-Path $PSScriptRoot 'panel.ps1'
$root = Split-Path $PSScriptRoot
$sdk = $true
$now = @{ engine = 'victory'; console = 'series-x'; dlss = 'performance' }
if (Get-Problem) { throw 'healthy launcher should show no problem' }
$script:ramNote = 'low memory'
if ((Get-Problem).text -ne 'low memory') { throw 'RAM warning lost' }
$script:ramNote = $null
$script:folderOk = $false
if (-not (Get-Problem).folders) { throw 'game folder validation lost' }
$script:folderOk = $true
$script:oldDriver = $true
if (-not (Get-Problem).text) { throw 'driver warning lost' }
Write-Host 'PASS: genuine warnings remain.'

# Test the actual panel switch construction with synthetic hardware and paths.
foreach ($name in 'Why', 'Vars', 'Streamline-Loaded') {
    $fn = $ast.Find({ param($node) $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq $name }, $true)
    . ([scriptblock]::Create($fn.Extent.Text))
}
function Find-Xess { 'C:\synthetic\xess' }
function Find-PresentMon { $script:presentMon }
$script:presentMonRefused = $null
$script:presentMon = $null
function Local($name) { if ($name -eq 'VICTORY_DLSS_DIR') { 'C:\synthetic\ngx' } }
function Test-XessFiles { $script:xessFiles }
$script:xessFiles = $false
$script:oldDriver = $false
$prebuilt = $false
$cards = @('NVIDIA GeForce RTX 4070 SUPER')
# The card's generation by its device id (gpu-arch.ps1); no report of a run and no unlock switch of this shell.
. (Join-Path $PSScriptRoot 'gpu-arch.ps1')
$env:LOCALAPPDATA = Join-Path ([IO.Path]::GetTempPath()) 'victory-test-none'
$env:VICTORY_MFG_UNLOCK = $null
$script:cardPnp = @{ 'NVIDIA GeForce RTX 4070 SUPER' = 'PCI\VEN_10DE&DEV_2783&SUBSYS_0' }
$hags = $true
$now = @{ engine = 'victory'; console = 'series-x'; res = '1440'; sr = 'dlss'; dlss = 'performance'; fg = 'xess'; reflex = 'boost'; model = 'e' }
if ((Why 'fg' 'xess')) { throw 'XeSS should be selectable with NGX SR' }
$lossless = $false
if (-not (Why 'lsfg' '1')) { throw 'Lossless Scaling must need the Steam app' }
if ((Why 'lsfg' '')) { throw 'Lossless Scaling off must always be allowed' }
$lossless = $true
if ((Why 'lsfg' '1')) { throw 'installed Lossless Scaling must be selectable' }
$v = Vars
foreach ($key in 'VICTORY_FRAMEGEN', 'VICTORY_FRAME_GEN', 'VICTORY_REFLEX', 'VICTORY_STREAMLINE_PRESENT', 'VICTORY_DLSS_RR') {
    if ($v[$key] -ne '0') { throw "$key must be off for XeSS" }
}
if ($v.VICTORY_XESS_FG -ne '1' -or $v.VICTORY_DLSS -ne 'ngx' -or $v.VICTORY_DLSS_MODE -ne 'performance' -or $v.VICTORY_DLSS_PRESET -ne 'e' -or $v.VICTORY_NATIVE_1440P -ne '1' -or $v.VICTORY_XESS_DIR -ne 'C:\synthetic\xess' -or $v.VICTORY_DLSS_DIR -ne 'C:\synthetic\ngx') { throw 'XeSS preset lost its selected quality or SDK paths' }
$problem = Get-Problem
if (-not $problem.xess -or -not $problem.act) { throw 'missing XeSS DLLs must offer the official download' }
$script:xessFiles = $true
if (Get-Problem) { throw 'valid XeSS selection should not show a missing SDK warning' }
$now.dlss = 'off'
if (-not (Why 'fg' 'xess')) { throw 'XeSS needs DLSS SR' }
$now.dlss = 'performance'
$prebuilt = $true
if (-not (Why 'fg' 'xess')) { throw 'prebuilt without NGX must reject XeSS' }
$now.sr = 'xess'
if (Why 'fg' 'xess') { throw 'XeSS SR does not need NGX' }
if (-not (Why 'fg' '2')) { throw 'NVIDIA FG must not combine with XeSS SR' }
$now.fg = 'xess-adaptive'
$now.xessui = 'interpolate'
$now.xessdefer = '1'
$v = Vars
if ($v.VICTORY_XESS_SR -ne '1' -or $v.VICTORY_DLSS -ne '0' -or $v.VICTORY_DLSS_MODE -ne 'performance' -or $v.VICTORY_XESS_FG -ne '1' -or $v.VICTORY_XESS_ADAPTIVE -ne '1' -or $v.VICTORY_XESS_UI -ne 'interpolate' -or $v.VICTORY_XESS_DEFER_TAG -ne '1' -or $v.VICTORY_NATIVE_1440P -ne '1') { throw 'XeSS SR/adaptive configuration lost' }
foreach ($key in 'VICTORY_FRAMEGEN', 'VICTORY_FRAME_GEN', 'VICTORY_REFLEX', 'VICTORY_STREAMLINE_PRESENT', 'VICTORY_DLSS_RR') {
    if ($v[$key] -ne '0') { throw "$key must be off for XeSS SR" }
}
$now.fg = '0'
$v = Vars
if ($v.VICTORY_XESS_SR -ne '1' -or $v.VICTORY_XESS_FG -ne '0' -or $v.VICTORY_XESS_ADAPTIVE -ne '0' -or $v.VICTORY_XESS_DEFER_TAG -ne '0' -or $v.VICTORY_XESS_UI -ne 'auto') { throw 'XeSS SR alone must not enable FG options' }
$script:xessFiles = $false
if (-not (Get-Problem).xess) { throw 'XeSS SR alone requires SDK' }
$script:xessFiles = $true
$now.sr = 'dlss'
$prebuilt = $false
$now.fg = '2'
$v = Vars
if ($v.VICTORY_XESS_FG -ne '0' -or $v.VICTORY_DLSS -ne '1' -or $v.VICTORY_FRAMEGEN -ne '1' -or $v.VICTORY_FRAMEGEN_X -ne '2' -or $v.VICTORY_FRAME_GEN -ne '0' -or $v.VICTORY_REFLEX -ne 'boost') { throw 'existing Series X DLSS FG settings changed' }
$now.console = 'series-s'
$v = Vars
if ($v.VICTORY_XESS_FG -ne '0' -or $v.VICTORY_DLSS -ne 'ngx' -or $v.VICTORY_FRAME_GEN -ne '1' -or $v.VICTORY_FRAMEGEN -ne '0') { throw 'existing Series S DLSS FG settings changed' }
# "Measure" records with PresentMon: it must say what is missing, and ask for nothing when off.
if (-not (Why 'measure' '1')) { throw 'Measure must say that PresentMon is missing' }
$script:presentMonRefused = "'D:\tools\PresentMon.exe' can be changed by S-1-5-32-545"
if ((Why 'measure' '1') -notmatch 'S-1-5-32-545') { throw 'Measure must name the PresentMon that an ordinary user can rewrite' }
$script:presentMonRefused = $null
if (Why 'measure' '') { throw 'Measure off must always be allowed' }
$script:presentMon = 'C:\synthetic\PresentMon-2.6.0-x64.exe'
if (Why 'measure' '1') { throw 'Measure must be selectable with PresentMon present' }
$now.measure = '1'
$v = Vars
if (@($v.Keys | Where-Object { $_ -like '*MEASURE*' -or $_ -like '*PRESENTMON*' }).Count) { throw 'Measure must not change the game environment (the picture and the timing stay the same)' }
# Reflex by itself needs Streamline (VICTORY_DLSS=1): Series X or a release package, frame generation or not.
$now.console = 'series-x'; $now.fg = '0'; $now.reflex = 'on'
$v = Vars
if ($v.VICTORY_DLSS -ne '1' -or $v.VICTORY_STREAMLINE_PRESENT -ne '1' -or $v.VICTORY_FRAMEGEN -ne '0' -or $v.VICTORY_REFLEX -ne 'on') { throw 'Series X with frame generation off must ask Reflex by itself through Streamline' }
if (Why 'reflex' 'on') { throw 'Reflex must be selectable on Series X with frame generation off' }
$now.console = 'series-s'; $now.reflex = 'boost'
$v = Vars
if ($v.VICTORY_DLSS -ne 'ngx' -or $v.Contains('VICTORY_REFLEX')) { throw 'Reflex must not be asked where Streamline is not loaded (Series S from source: DLSS through NGX)' }
if (-not (Why 'reflex' 'on')) { throw 'Reflex must say it needs the Streamline path on Series S from source' }
if (-not (Why 'reflex' 'boost')) { throw 'Reflex boost must say it needs the Streamline path on Series S from source' }
if (Why 'reflex' '') { throw 'Reflex off must always be allowed' }
$prebuilt = $true
$v = Vars
if ($v.VICTORY_DLSS -ne '1' -or $v.VICTORY_REFLEX -ne 'boost') { throw 'a release package runs DLSS through Streamline, so Reflex must be asked' }
if (Why 'reflex' 'boost') { throw 'Reflex must be selectable in a release package' }
$prebuilt = $false
# The rule "Reflex is asked only where Streamline is loaded" is one table, shared with the launcher's Rust test.
foreach ($case in (Get-Content -Raw -LiteralPath (Join-Path $PSScriptRoot 'reflex-cases.json') | ConvertFrom-Json)) {
    $now.console = $case.console; $now.sr = $case.sr; $now.fg = $case.fg; $now.dlss = $case.dlss; $now.reflex = $case.reflex
    $prebuilt = [bool]$case.prebuilt
    $v = Vars
    $got = if ($v.Contains('VICTORY_REFLEX')) { $v.VICTORY_REFLEX } else { $null }
    if ($got -ne $case.expect) { throw "Reflex case '$($case.name)': expected '$($case.expect)', got '$got'" }
    $why = Why 'reflex' $case.reflex
    $selectable = ($case.expect -and $case.expect -ne '0') -or -not $case.reflex
    if ($case.panelChoice -and [bool]$why -eq [bool]$selectable) { throw "Reflex case '$($case.name)': the choice must be selectable exactly where Reflex is asked (said '$why')" }
}
$prebuilt = $false
Write-Host 'PASS: XeSS SR, fixed/adaptive FG, HUD and deferred tagging; existing DLSS modes preserved.'

# The panel tells the player when the recorder will not run, and does not start it (it refuses an existing folder).
$fn = $ast.Find({ param($node) $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq 'Start-Recorder' }, $true)
if (-not $fn) { throw 'Start-Recorder not found' }
# The function reads $PSScriptRoot, which is empty in a scriptblock made from text: name the scripts folder here. Whether a
# script is trusted is decided on plain data in test-trusted-path.ps1; here the answer is $script:untrusted.
. ([scriptblock]::Create($fn.Extent.Text.Replace('$PSScriptRoot', "'" + $PSScriptRoot.Replace("'", "''") + "'")))
$script:untrusted = $null
$script:checked = @()
function Test-TrustedExecutable([string]$path) { $script:checked += (Split-Path -Leaf $path); $script:untrusted }
$script:started = 0
$script:denied = $false
function Start-Process { [CmdletBinding()] param([string]$FilePath, [string]$Verb, [string]$WindowStyle, $ArgumentList) $script:started++; if ($script:denied) { throw 'denied' } }
$base = Join-Path ([IO.Path]::GetTempPath()) ('vpr-' + [guid]::NewGuid().ToString('N'))
try {
    New-Item -ItemType Directory -Path $base | Out-Null
    $said = Start-Recorder $base @('x')
    if ($said -notmatch 'j\u00e1 existe') { throw "an existing results folder must be told to the player, got: $said" }
    if ($script:started -ne 0) { throw 'the recorder must not start when its folder already exists' }
    if ($null -ne (Start-Recorder (Join-Path $base 'new') @('x'))) { throw 'a free folder must start the recorder without a message' }
    if ($script:started -ne 1) { throw 'the recorder must start once' }
    # The scripts run as administrator: when one of them can be changed by an ordinary user, nothing starts.
    $script:checked = @()
    $script:untrusted = 'it is writable by BUILTIN\Users'
    $before = $script:started
    $said = Start-Recorder (Join-Path $base 'untrusted') @('x')
    if ($said -notmatch 'N\u00c3O gravada' -or $said -notmatch 'BUILTIN') { throw "an untrusted script must be told to the player, got: $said" }
    if ($script:started -ne $before) { throw 'the recorder must not start when a script is untrusted' }
    if ($script:checked.Count -ne 1) { throw "the check must stop at the first untrusted script, got: $($script:checked -join ',')" }
    $script:untrusted = $null
    $script:checked = @()
    $null = Start-Recorder (Join-Path $base 'trusted') @('x')
    if (($script:checked -join ',') -ne 'measure.ps1,trusted-path.ps1,measure-timing.ps1') { throw "the three scripts must be checked, got: $($script:checked -join ',')" }
    $script:denied = $true
    $said = Start-Recorder (Join-Path $base 'refused') @('x')
    if ($said -notmatch 'administrador') { throw "a refusal of Windows must be told to the player, got: $said" }
    if ((Get-Content -Raw -LiteralPath (Join-Path $base 'refused\measure-status.txt')) -notmatch 'CANCELLED') { throw 'the refusal must also leave the note for the launcher' }
} finally { Remove-Item -LiteralPath $base -Recurse -Force -ErrorAction SilentlyContinue }
Write-Host 'PASS: the panel tells the player why a recording will not happen.'

# Shared play-defaults.txt loading and absence of retired switches in PowerShell launcher wrappers.
$deadSwitches = @('VICTORY_HEAP_SYNC_AT_SUBMIT', 'VICTORY_SPANS_QUICK', 'VICTORY_UNDER_PARTS', 'VICTORY_RTV_STRIDE_112')
foreach ($launcherName in 'play-foxhound.ps1', 'play.ps1') {
    $launcherPath = Join-Path $PSScriptRoot $launcherName
    $text = Get-Content -Raw -LiteralPath $launcherPath
    $parseErrors = $null
    [void][System.Management.Automation.Language.Parser]::ParseFile($launcherPath, [ref]$null, [ref]$parseErrors)
    if ($parseErrors.Count) { throw "$launcherName failed to parse: $($parseErrors -join '; ')" }
    if ($text -notmatch 'play-defaults\.txt') { throw "$launcherName must load apps\\victory\\play-defaults.txt" }
    foreach ($dead in $deadSwitches) {
        if ($text -match [regex]::Escape($dead)) { throw "$launcherName must not set retired switch $dead" }
    }
}
$foxhoundText = Get-Content -Raw -LiteralPath (Join-Path $PSScriptRoot 'play-foxhound.ps1')
if ($foxhoundText -notmatch 'LOCALAPPDATA.*victory\\victory-settings\.txt') { throw 'play-foxhound.ps1 must read %LOCALAPPDATA%\\victory\\victory-settings.txt' }
if ($foxhoundText -notmatch 'ConvertTo-Json -Compress') { throw 'play-foxhound.ps1 must encode VICTORY_MENU_ARGS as a JSON array' }
Write-Host 'PASS: play-foxhound.ps1 and play.ps1 load play-defaults.txt without retired switches.'
