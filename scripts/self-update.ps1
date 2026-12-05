# Updates a release package in place (the panel starts a copy of this file from %TEMP% and closes itself).
#   self-update.ps1 -Root <install folder> [-Tag <tag>] [-WaitPid <panel pid>] [-NoRestart]
# Downloads butucas-build-<tag>-windows-x64.zip and its .sha256 from the latest GitHub release, checks the SHA-256, unpacks to a
# temp folder and copies it over the install folder. Nothing is deleted: files the zip lacks stay (local.cmd, nvidia-sdk\, ...);
# local.cmd and nvidia-sdk\ are never overwritten. The old victory.exe stays as victory.prev.exe for one rollback.
# The player's data, cache and controls live in %LOCALAPPDATA%\victory, outside the folder, and are not touched.
param([Parameter(Mandatory)][string]$Root, [string]$Tag, [int]$WaitPid = 0, [switch]$NoRestart)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$pt = 'pt' -in (Get-UICulture).TwoLetterISOLanguageName, (Get-Culture).TwoLetterISOLanguageName
if ($env:VICTORY_PANEL_LANG) { $pt = $env:VICTORY_PANEL_LANG -eq 'pt' }
function T([string]$a, [string]$b) { if ($pt) { $a } else { $b } }
$Root = (Resolve-Path -LiteralPath $Root).Path.TrimEnd('\')
$work = Join-Path ([IO.Path]::GetTempPath()) ('butucas-update-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
$api = if ($env:VICTORY_RELEASE_API) { $env:VICTORY_RELEASE_API } else { 'https://api.github.com/repos/lennix1337/butucas-build/releases/latest' }
$moved = $false
try {
    if (Get-Process victory -ErrorAction SilentlyContinue | Where-Object { $_.Path -and $_.Path.StartsWith("$Root\", [StringComparison]::OrdinalIgnoreCase) }) {
        throw (T 'O jogo está aberto nesta pasta. Feche o jogo e tente de novo.' 'The game is running from this folder. Close it and try again.')
    }
    if ($WaitPid) { Write-Host (T 'Esperando o painel fechar...' 'Waiting for the panel to close...'); Wait-Process -Id $WaitPid -Timeout 30 -ErrorAction SilentlyContinue }
    [void](New-Item -ItemType Directory -Force $work)
    $rel = Invoke-RestMethod $api -UserAgent 'butucas-build-launcher' -TimeoutSec 20
    if (-not $Tag) { $Tag = $rel.tag_name }
    $name = "butucas-build-$Tag-windows-x64"
    $zipAsset = $rel.assets | Where-Object name -eq "$name.zip" | Select-Object -First 1
    $shaAsset = $rel.assets | Where-Object name -eq "$name.zip.sha256" | Select-Object -First 1
    if (-not $zipAsset -or -not $shaAsset) { throw (T "A versão $Tag não tem $name.zip." "Release $Tag has no $name.zip.") }
    Write-Host (T "Baixando $Tag ($([math]::Round($zipAsset.size / 1MB)) MB)..." "Downloading $Tag ($([math]::Round($zipAsset.size / 1MB)) MB)...")
    $zip = Join-Path $work "$name.zip"
    Invoke-WebRequest $zipAsset.browser_download_url -OutFile $zip -UserAgent 'butucas-build-launcher' -TimeoutSec 600
    $want = ((Invoke-RestMethod $shaAsset.browser_download_url -UserAgent 'butucas-build-launcher' -TimeoutSec 30).ToString().Trim() -split '\s+')[0].ToLower()
    $fs = [IO.File]::OpenRead($zip)
    $got = try { ([BitConverter]::ToString([Security.Cryptography.SHA256]::Create().ComputeHash($fs)) -replace '-', '').ToLower() } finally { $fs.Dispose() }
    if ($want -ne $got) { throw (T 'O SHA-256 do arquivo não confere. Nada foi alterado.' 'The file SHA-256 does not match. Nothing was changed.') }
    # An install that carries the release key takes only a package signed with it (release.yml signs).
    $keyFile = Join-Path $Root 'scripts\release-key.pub.xml'
    if (Test-Path -LiteralPath $keyFile) {
        $sigAsset = $rel.assets | Where-Object name -eq "$name.zip.sig" | Select-Object -First 1
        if (-not $sigAsset) { throw (T "A versão $Tag não tem assinatura. Nada foi alterado." "Release $Tag is not signed. Nothing was changed.") }
        $sigFile = Join-Path $work "$name.zip.sig"
        Invoke-WebRequest $sigAsset.browser_download_url -OutFile $sigFile -UserAgent 'butucas-build-launcher' -TimeoutSec 30
        $rsa = New-Object Security.Cryptography.RSACryptoServiceProvider
        $rsa.FromXmlString([IO.File]::ReadAllText($keyFile))
        $signed = $rsa.VerifyData([IO.File]::ReadAllBytes($zip), [Security.Cryptography.CryptoConfig]::MapNameToOID('SHA256'), [IO.File]::ReadAllBytes($sigFile))
        if (-not $signed) { throw (T 'A assinatura do pacote não confere. Nada foi alterado.' 'The package signature does not match. Nothing was changed.') }
    }
    Write-Host (T 'SHA-256 conferido. Descompactando...' 'SHA-256 matches. Unpacking...')
    $out = Join-Path $work 'x'
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    [IO.Compression.ZipFile]::ExtractToDirectory($zip, $out)
    $src = Join-Path $out $name
    if (-not (Test-Path (Join-Path $src 'target\release\victory.exe'))) { throw (T 'O pacote não tem victory.exe.' 'The package has no victory.exe.') }

    $exe = Join-Path $Root 'target\release\victory.exe'
    $prev = Join-Path $Root 'target\release\victory.prev.exe'
    if (Test-Path $exe) { Copy-Item $exe $prev -Force; $moved = $true }
    Write-Host (T 'Copiando os arquivos...' 'Copying files...')
    # No /MIR: nothing in the install folder is deleted. local.cmd and nvidia-sdk are the player's.
    & robocopy $src $Root /E /R:2 /W:1 /NFL /NDL /NJH /NJS /NP /XF local.cmd PREBUILT /XD nvidia-sdk | Out-Null
    if ($LASTEXITCODE -ge 8) { throw (T "A cópia falhou (robocopy $LASTEXITCODE)." "The copy failed (robocopy $LASTEXITCODE).") }
    # The version marker goes last: a copy that failed half way keeps the old one, and the update is offered again.
    $mark = 'target\release\PREBUILT'
    Copy-Item -LiteralPath (Join-Path $src $mark) -Destination (Join-Path $Root $mark) -Force
    Write-Host ''
    Write-Host (T "Pronto: versão $Tag instalada. A anterior ficou em target\release\victory.prev.exe." "Done: version $Tag installed. The previous one is kept as target\release\victory.prev.exe.")
    if (-not $NoRestart) { Start-Process (Join-Path $Root 'Launcher.cmd') -WorkingDirectory $Root; Start-Sleep 2 }
} catch {
    if ($moved -and (Test-Path $prev)) { Copy-Item $prev $exe -Force -ErrorAction SilentlyContinue }
    Write-Host ''
    Write-Host (T 'A atualização falhou: ' 'The update failed: ') -NoNewline
    Write-Host $_.Exception.Message
    Read-Host (T 'Enter para fechar' 'Press Enter to close') | Out-Null
    exit 1
} finally {
    Remove-Item $work -Recurse -Force -ErrorAction SilentlyContinue
}
