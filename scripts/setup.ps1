# One entry point for a player: checks what is needed, offers to install what is missing, gets NVIDIA's files, asks for the
# folders of the player's own copy, builds the exe when it is out of date and opens the launcher. Safe to run again: each
# step looks first and does nothing when it is done. COMECE-AQUI.cmd / START-HERE.cmd run it.
#   setup.ps1 -Check    only reports what is missing; changes nothing and asks nothing.
#   setup.ps1 -Diagnostico   puts a short text on the clipboard (and prints it) for whoever is helping: see AJUDA.md.
param([switch]$Check, [switch]$Diagnostico)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
Set-Location $root
# Same rule as the panel: Windows' language or its regional format; VICTORY_PANEL_LANG=en (or pt) forces one.
$pt = if ($env:VICTORY_PANEL_LANG) { $env:VICTORY_PANEL_LANG -eq 'pt' } else { 'pt' -in (Get-UICulture).TwoLetterISOLanguageName, (Get-Culture).TwoLetterISOLanguageName }
$pf86 = [Environment]::GetEnvironmentVariable('ProgramFiles(x86)')
function T([string]$p, [string]$e) { if ($pt) { $p } else { $e } }
function Say([string]$m, [string]$c = 'Gray') { Write-Host $m -ForegroundColor $c }
function Ok([string]$m) { Say ("[ok] " + $m) Green }
function Miss([string]$m) { Say ("[" + (T 'falta' 'missing') + "] " + $m) Yellow }
function Ask([string]$q) {
    if ($Check) { return $false }
    $a = Read-Host ($q + ' ' + (T '[S/n]' '[Y/n]'))
    return ($a -eq '' -or $a -match '^(s|y)')
}
function AskNo([string]$q) {
    if ($Check) { return $false }
    $a = Read-Host ($q + ' ' + (T '[s/N]' '[y/N]'))
    return ($a -match '^(s|y)')
}
function Refresh-Path {
    $env:Path = [Environment]::GetEnvironmentVariable('Path', 'Machine') + ';' + [Environment]::GetEnvironmentVariable('Path', 'User') + ';' + "$env:USERPROFILE\.cargo\bin"
}
function Has-Winget { [bool](Get-Command winget -ErrorAction SilentlyContinue) }
function Install-With-Winget([string]$id, [string]$extra = '') {
    if (-not (Has-Winget)) { Say (T 'O winget nao existe neste Windows. Instale a mao: veja o endereco acima.' 'winget is not on this Windows. Install by hand: see the address above.') 'Red'; return $false }
    $a = @('install', '--id', $id, '-e', '--accept-package-agreements', '--accept-source-agreements')
    if ($extra) { $a += @('--override', $extra) }
    & winget @a
    $code = $LASTEXITCODE
    Refresh-Path
    return ($code -eq 0)
}
Refresh-Path
. (Join-Path $PSScriptRoot 'folders.ps1')
. (Join-Path $PSScriptRoot 'replace-pack.ps1')
if ($Diagnostico) {
    $d = Get-Diagnostic
    Write-Host $d
    try { Set-Clipboard -Value $d; Say '' ; Say (T 'Copiado. Cole numa conversa com quem esta ajudando.' 'Copied. Paste it in a chat with whoever is helping.') 'Green' } catch { }
    exit 0
}
$stop = @()   # what still blocks playing, said again at the end

Say ''
Say (T '== Butuca''s Build: preparar e jogar ==' '== Butuca''s Build: set up and play ==') 'Cyan'
Say (T 'Cada passo olha primeiro e so mexe no que falta. Pode rodar de novo quando quiser.' 'Each step looks first and only changes what is missing. Run it again any time.')
Say ''

# 1. Windows 11
if ([Environment]::OSVersion.Version.Build -ge 22000) { Ok 'Windows 11' }
else { Miss (T 'Precisa do Windows 11 (64 bits). Atualize o Windows e rode de novo.' 'Needs Windows 11 (64-bit). Update Windows and run this again.'); $stop += 'Windows 11' }

# 2. NVIDIA RTX card and driver (nothing to install here: the driver comes from NVIDIA)
$gpu = @(Get-CimInstance Win32_VideoController | Where-Object { $_.Name -match 'NVIDIA.*RTX' })
if ($gpu.Count -gt 0) { Ok ("NVIDIA: " + $gpu[0].Name + ', driver ' + $gpu[0].DriverVersion) }
else {
    Miss (T 'Nao achei uma placa NVIDIA RTX. Este programa so roda em placa RTX. Se voce tem uma, instale o driver: https://www.nvidia.com/drivers' 'No NVIDIA RTX card found. This only runs on an RTX card. If you have one, install the driver: https://www.nvidia.com/drivers')
    $stop += 'NVIDIA RTX'
}

# A release zip carries target\release\PREBUILT and the built exe: no Rust, no C++ tools, no DLSS SDK and no build.
# A source checkout has neither file and takes the whole path below.
$exe = Join-Path $root 'target\release\victory.exe'
$prebuilt = (Test-Path (Join-Path $root 'target\release\PREBUILT')) -and (Test-Path $exe)
if ($prebuilt) { Ok (T 'Programa ja compilado (pacote de lancamento).' 'Program already built (release package).') }

# 3. Rust (the toolchain version is pinned by rust-toolchain.toml; cargo fetches it on the first build)
if ($prebuilt) { }
elseif (Get-Command cargo -ErrorAction SilentlyContinue) { Ok 'Rust (cargo)' }
else {
    Miss (T 'Falta o Rust (https://rustup.rs).' 'Rust is missing (https://rustup.rs).')
    if (Ask (T 'Instalar o Rust agora com o winget?' 'Install Rust now with winget?')) { [void](Install-With-Winget 'Rustlang.Rustup') }
    if (Get-Command cargo -ErrorAction SilentlyContinue) { Ok 'Rust (cargo)' } else { $stop += 'Rust' }
}

# 4. Visual Studio Build Tools with the C++ workload (the linker)
$vswhere = Join-Path $pf86 'Microsoft Visual Studio\Installer\vswhere.exe'
function Has-Cpp { (Test-Path $vswhere) -and [bool](& $vswhere -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath) }
if ($prebuilt) { }
elseif (Has-Cpp) { Ok 'Visual Studio Build Tools (C++)' }
else {
    Miss (T 'Faltam as Ferramentas de Build do Visual Studio com "Desenvolvimento para desktop com C++" (https://visualstudio.microsoft.com/downloads, em "Ferramentas para Visual Studio").' 'Visual Studio Build Tools with "Desktop development with C++" is missing (https://visualstudio.microsoft.com/downloads, under "Tools for Visual Studio").')
    if (Ask (T 'Instalar agora com o winget? (grande, pede permissao de administrador)' 'Install now with winget? (large, asks for administrator rights)')) {
        [void](Install-With-Winget 'Microsoft.VisualStudio.2022.BuildTools' '--passive --wait --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended')
    }
    if (Has-Cpp) { Ok 'Visual Studio Build Tools (C++)' } else { $stop += 'Visual Studio Build Tools' }
}

# 5. NVIDIA's DLSS SDK, for the build (scripts/dlss/fetch.sh: NVIDIA's own GitHub, licence saved beside it)
$sdk = if ($env:VICTORY_DLSS_SDK) { $env:VICTORY_DLSS_SDK } else { Join-Path $root 'third_party\dlss' }
$sdkLib = Join-Path $sdk 'lib\Windows_x86_64\x64\nvsdk_ngx_d.lib'
function Find-Bash { @("$env:ProgramFiles\Git\bin\bash.exe", "$pf86\Git\bin\bash.exe") | Where-Object { Test-Path $_ } | Select-Object -First 1 }
if ($prebuilt) { }
elseif (Test-Path $sdkLib) { Ok (T 'DLSS SDK da NVIDIA' 'NVIDIA DLSS SDK') }
else {
    Miss (T 'Faltam os arquivos do DLSS da NVIDIA para compilar (pequenos, vem do GitHub da NVIDIA, sob a licenca dela). Sem eles o jogo cai uns 50 s depois de abrir.' 'NVIDIA''s DLSS files for the build are missing (small, from NVIDIA''s GitHub, under its licence). Without them the title dies some 50 s in.')
    $bash = Find-Bash
    if (-not $bash -and (Ask (T 'Isso usa o bash do Git. Instalar o Git agora com o winget?' 'This uses the bash that comes with Git. Install Git now with winget?'))) {
        [void](Install-With-Winget 'Git.Git')
        $bash = Find-Bash
    }
    if ($bash -and (Ask (T 'Baixar os arquivos do DLSS agora?' 'Download the DLSS files now?'))) {
        & $bash (Join-Path $root 'scripts/dlss/fetch.sh')
    }
    if (-not (Test-Path $sdkLib)) { $stop += 'DLSS SDK' }
}

# 6. NVIDIA's run-time files (about 70 MB; the panel and the title use them): scripts/get-nvidia-sdks.ps1
$rt = Join-Path $root 'nvidia-sdk\Streamline\bin\x64\sl.dlss.dll'
# RTX 30 and 20: DLSS frame generation also needs one file that is not NVIDIA's (gpu-arch.ps1).
. (Join-Path $PSScriptRoot 'gpu-arch.ps1')
$arch = @(Get-CimInstance Win32_VideoController | ForEach-Object { Get-GpuArch $_.PNPDeviceID } | Where-Object { $_ -ne 'other' }) | Select-Object -First 1
$unlocker = $arch -in 'ampere', 'turing' -and (Get-MfgUnlock) -ne '0' -and -not (Test-MfgUnlockerFile (Get-MfgUnlockerPath)) -and -not (Test-Path -LiteralPath (Get-MfgDeclinedPath))
$unlockerLine = T 'Nesta RTX 30/20 a geracao de quadros precisa tambem do MFG Unlocker, de dashdogy (MIT, nao oficial, nao e da NVIDIA), baixado do GitHub dele (6 MB).' 'On this RTX 30/20 card frame generation also needs MFG Unlocker, by dashdogy (MIT, unofficial, not NVIDIA''s), from its GitHub (6 MB).'
if (Test-Path $rt) {
    Ok (T 'Arquivos de execucao da NVIDIA' 'NVIDIA run-time files')
    if ($unlocker) {
        Miss $unlockerLine
        if (AskNo (T 'Baixar o MFG Unlocker agora?' 'Download MFG Unlocker now?')) {
            try { & (Join-Path $PSScriptRoot 'get-nvidia-sdks.ps1') -UnlockerOnly -Unlocker } catch { Say (T 'Nao baixou; o jogo abre sem geracao de quadros.' 'Not downloaded; the title opens without frame generation.') 'Yellow' }
        } elseif (-not $Check) { Set-MfgDeclined }
    }
}
else {
    Miss (T 'Faltam os arquivos de execucao da NVIDIA (uns 70 MB, do GitHub da NVIDIA).' 'NVIDIA''s run-time files are missing (some 70 MB, from NVIDIA''s GitHub).')
    if (Ask (T 'Baixar agora?' 'Download now?')) {
        $with = @{}
        if ($unlocker) {
            Say $unlockerLine 'Yellow'
            if (AskNo (T 'Baixar tambem o MFG Unlocker?' 'Download MFG Unlocker too?')) { $with.Unlocker = $true } else { Set-MfgDeclined }
        }
        try { & (Join-Path $PSScriptRoot 'get-nvidia-sdks.ps1') @with } catch { Say (T 'Nao baixou; o jogo abre sem eles, com a ampliacao propria.' 'Not downloaded; the title still opens, with its own upscaling.') 'Yellow' }
    }
}

# 7. The player's folders go to local.cmd (not in Git): Play-VIctory.cmd and the panel read it. Checks and saving: folders.ps1.
# Caches and saves go under the player's profile unless local.cmd already says otherwise (the launcher's own default is a D: drive).
if (-not (Local-Get 'VICTORY_DATA_DIR') -and -not $Check) { Local-Set 'VICTORY_DATA_DIR' (Join-Path $env:LOCALAPPDATA 'victory\data') }
if (-not (Local-Get 'VICTORY_CACHE_DIR') -and -not $Check) { Local-Set 'VICTORY_CACHE_DIR' (Join-Path $env:LOCALAPPDATA 'victory\cache') }

# Asks for one folder: a typed path, Enter or ? for a window. Saves it only when it passes its check.
function Ask-Folder([hashtable]$f, [string]$prompt) {
    $p = (Read-Host $prompt).Trim().Trim('"')
    if (-not $p -or $p -eq '?') { $p = Pick-Folder $f.label (Folder-Value $f) }
    if (-not $p) { return $false }
    $c = Folder-Check $f $p
    if ($c.ok) { Local-Set $f.key $p; Ok ((T 'Guardada em local.cmd: ' 'Saved in local.cmd: ') + $p); return $true }
    Say $c.msg 'Red'
    return $false
}
$gameF = $script:Folders | Where-Object { $_.kind -eq 'game' }

$c = Folder-Check $gameF (Folder-Value $gameF)
if ($c.ok) { Ok ($gameF.label + ': ' + (Folder-Value $gameF)) }
else {
    Miss (T 'Falta a pasta do jogo: a pasta da SUA copia, obtida legalmente (a que tem o executavel dele). Este projeto nao fornece nem ajuda a achar copias.' 'The game folder is missing: the folder of YOUR own, lawfully obtained copy (the one with its executable). This project does not provide or help find copies.')
    if (-not $Check) { [void](Ask-Folder $gameF (T 'Cole o caminho da pasta do jogo (ou Enter para escolher numa janela)' 'Paste the path of the game folder (or Enter to pick it in a window)')) }
    if (-not (Folder-Check $gameF (Folder-Value $gameF)).ok) { $stop += (T 'pasta do jogo' 'game folder') }
}

# A run with everything set can still change a folder: one question, No by default.
if (-not $Check -and $stop.Count -eq 0 -and (AskNo (T 'Quer trocar alguma pasta (jogo, dados ou cache)?' 'Do you want to change a folder (game, data or cache)?'))) {
    foreach ($f in $script:Folders) {
        Say ('')
        Say ($f.label + ': ' + (Folder-Value $f))
        $a = (Read-Host (T 'Enter mantem; cole um caminho para trocar; ? abre uma janela; - volta ao padrao' 'Enter keeps; paste a path to change; ? opens a window; - goes back to the default')).Trim().Trim('"')
        if (-not $a) { continue }
        if ($a -eq '-') {
            if ($f.kind -eq 'game') { Say (T 'A pasta do jogo nao tem padrao.' 'The game folder has no default.') 'Yellow' } else { Local-Clear $f.key; Ok (T 'Voltou ao padrao.' 'Back to the default.') }
            continue
        }
        if ($f.kind -in 'data', 'cache') { Say (T 'Atencao: o que ja esta na pasta antiga nao e movido. Copie-a para a nova se quiser manter os saves.' 'Note: what is in the old folder is not moved. Copy it to the new one if you want to keep your saves.') 'Yellow' }
        $p = if ($a -eq '?') { Pick-Folder $f.label (Folder-Value $f) } else { $a }
        if (-not $p) { continue }
        $c = Folder-Check $f $p
        if ($c.ok) { Local-Set $f.key $p; Ok ((T 'Guardada em local.cmd: ' 'Saved in local.cmd: ') + $p) } else { Say $c.msg 'Red' }
    }
}

# 8. Build the exe unless it came built (release package) or is newer than every source file.
function Build-Stale {
    if ($prebuilt) { return $false }
    if (-not (Test-Path $exe)) { return $true }
    $t = (Get-Item $exe).LastWriteTime
    $src = @(Get-ChildItem -Path (Join-Path $root 'crates'), (Join-Path $root 'apps') -Recurse -File -Include *.rs, *.toml, build.rs)
    # What the program embeds: the title files of the tree and, where this PC has them, the replacement programs.
    $src += @(Get-ChildItem -Path (Join-Path $root 'compat') -File)
    if ($env:VICTORY_REPLACE_PACK_DIR) { $src += @(Get-ChildItem -LiteralPath $env:VICTORY_REPLACE_PACK_DIR -Recurse -File -ErrorAction SilentlyContinue) }
    $locks = @('Cargo.lock', 'Cargo.toml', 'rust-toolchain.toml', 'title.toml', 'bcpack-tables.bin') | ForEach-Object { Get-Item (Join-Path $root $_) }
    $latest = ($src + $locks | Sort-Object LastWriteTime -Descending | Select-Object -First 1).LastWriteTime
    return $latest -gt $t
}
$canBuild = (Get-Command cargo -ErrorAction SilentlyContinue) -and (Has-Cpp)
$packSays = if ($prebuilt) { '' } else { Set-ReplacePack (Local-Get 'VICTORY_DATA_DIR') }
if (-not (Build-Stale)) { Ok (T 'O programa ja esta compilado e em dia.' 'The program is built and up to date.') }
elseif ($Check) { Miss (T 'Falta compilar (ou esta velho): cargo build --release --locked -p victory' 'Needs a build (or is out of date): cargo build --release --locked -p victory') }
elseif (-not $canBuild) { Say (T 'Nao da para compilar antes de resolver o que falta acima.' 'Cannot build before what is missing above is fixed.') 'Yellow' }
else {
    Say (T 'Compilando. Na primeira vez leva de 10 a 30 minutos; o Rust baixa o que precisa. Nao feche a janela.' 'Building. The first time takes 10 to 30 minutes; Rust fetches what it needs. Do not close this window.') 'Cyan'
    if (-not $env:VICTORY_DLSS_SDK -and (Test-Path $sdkLib)) { $env:VICTORY_DLSS_SDK = $sdk }
    Say $packSays
    & cargo build --release --locked -p victory
    if ($LASTEXITCODE -ne 0) { Say (T 'A compilacao falhou: leia o erro acima.' 'The build failed: read the error above.') 'Red'; $stop += (T 'compilacao' 'build') }
    else { Ok (T 'Compilado.' 'Built.') }
}

# Check the game's executable against the title facts the program holds before opening the launcher.
if ($stop.Count -eq 0 -and -not (Build-Stale)) {
    $game = Folder-Value $gameF
    $gameExe = Join-Path $game 'game_scarlett_master.exe'
    if (-not (Test-Path -LiteralPath $gameExe -PathType Leaf)) { $gameExe = Join-Path $game 'gta6.exe' }
    & $exe check-title $gameExe
    if ($LASTEXITCODE -ne 0) {
        Miss (T 'O executavel do jogo nao passou na verificacao: o programa conhece outra versao dele.' 'The game''s executable failed validation: the program knows another build of it.')
        $stop += (T 'versao do jogo' 'game build')
    }
}

# 8b. Memory: the shared check (scripts/memcheck.ps1, also used by the panel). Warns only.
. (Join-Path $PSScriptRoot 'memcheck.ps1')
try {
    $mem = Get-MemoryCheck
    if ($mem.ok) { Ok ((T 'Memoria: ' 'Memory: ') + $mem.text) } else { Say $mem.text 'Yellow' }
} catch { }

# 9. The launcher.
Say ''
if ($Check) { Say (T 'Modo -Check: nada foi mudado.' '-Check mode: nothing was changed.'); if ($stop.Count) { exit 1 } else { exit 0 } }
if ($stop.Count -gt 0 -or -not (Test-Path $exe)) {
    Say ((T 'Ainda falta: ' 'Still missing: ') + ($stop -join ', ')) 'Yellow'
    Say (T 'Resolva isso e rode COMECE-AQUI.cmd de novo.' 'Fix that and run START-HERE.cmd again.') 'Yellow'
    exit 1
}
Say (T 'Tudo pronto. Abrindo o Launcher.' 'All set. Opening the launcher.') 'Green'
Start-Process (Join-Path $root 'Launcher.cmd')
