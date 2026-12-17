# Pure policy and mocked early exits. Never invoke EmptyWorkingSet or purge.
$ErrorActionPreference = 'Stop'
$scriptPath = Join-Path $PSScriptRoot 'clean-memory.ps1'
$tokens = $null
$errors = $null
$ast = [System.Management.Automation.Language.Parser]::ParseFile($scriptPath, [ref]$tokens, [ref]$errors)
if ($errors.Count) { throw ($errors | Out-String) }
$fn = $ast.Find({ param($n) $n -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq 'Test-EnoughRoom' }, $true)
. ([scriptblock]::Create($fn.Extent.Text))
function Memory($available, $commit, $limit) {
    [pscustomobject]@{AvailableMBytes=$available; CommittedBytes=$commit; CommitLimit=$limit; ModifiedPageListBytes=0}
}
if (-not (Test-EnoughRoom (Memory 20890 15GB 48GB))) { throw 'ample headroom must skip' }
if (-not (Test-EnoughRoom (Memory 20480 24GB 48GB))) { throw 'exact boundary must skip' }
if (Test-EnoughRoom (Memory 20479 15GB 48GB)) { throw 'low physical headroom' }
if (Test-EnoughRoom (Memory 22000 25GB 48GB)) { throw 'low commit headroom' }
if (Test-EnoughRoom (Memory 22000 49GB 48GB)) { throw 'invalid commitment' }
if (Test-EnoughRoom $null) { throw 'unknown memory is not ample' }

# The actual script must return before loading its native cleanup methods.
function Get-CimInstance { param($ClassName, $ErrorAction) Memory 20890 15GB 48GB }
function Get-Process { param($Name, $ErrorAction) if ($testState.Active) { [pscustomobject]@{Path=$testState.Runner} } }
function Add-Type { throw 'test must never reach cleanup' }
$testState = [pscustomobject]@{Runner=[IO.Path]::GetFullPath((Join-Path $PSScriptRoot 'victory.exe')); Active=$false}
$out = & $scriptPath -Runner $testState.Runner -IfLow
if ($LASTEXITCODE -ne 0 -or "$out" -notmatch 'sufficient startup headroom') { throw 'ample launch did not skip' }
$testState.Active = $true
$out = & $scriptPath -Runner $testState.Runner -IfLow
if ($LASTEXITCODE -ne 2 -or "$out" -notmatch 'no process stopped') { throw "active runner not protected: rc=$LASTEXITCODE output=$out" }
'PASS: 6 headroom cases and 2 non-destructive early exits'
