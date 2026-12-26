# The launcher's panel (Launcher.cmd): pick picture, performance, controls and tests, press play.
# It only sets VICTORY_... variables and starts Play-VIctory.cmd, whose defaults stand for everything not shown here.
# Tabs: Imagem, Desempenho, Controles, Experimental (not proven here, amber), Diagnóstico, Pastas (the folders, changeable any time; help;
# the diagnostic text to copy). The folders live in local.cmd (scripts\folders.ps1, shared with setup.ps1).
# A dot after a value marks the panel's default; a row whose choice differs from it says so.
# Choices are kept in %LOCALAPPDATA%\victory\panel.json; each start's variables are written to panel-launch.cmd beside it.
# The Controles tab is the exception: its choices and the keyboard's keys live in %LOCALAPPDATA%\victory\controls.txt, the file the game reads
# itself at start (crates\victory-gpu\src\keybinds.rs) and the F1 menu writes at every change, so both show the same keys.
# The game's messages go to %LOCALAPPDATA%\victory\logs\last-run.log (the run before it is not kept).
#   panel.ps1 -Print                     writes the variables of the saved choices, against the launcher's defaults, and stops
#   panel.ps1 -Print -Preset padrao -Set 'dlss=quality,fg=2'   the same, from a preset and overrides (saved choices ignored, nothing saved)
#   panel.ps1 -Shot out.png [-Scale 2] [-OpenTab 3] [-Scroll 700]   draws the panel's own window to a PNG (at 100 % or 200 %, the tab scrolled by that many pixels) and stops
#   The language follows Windows; VICTORY_PANEL_LANG=en (or pt) forces one. VICTORY_CONTROLS_FILE names another controls file.
param([switch]$Print, [string]$Preset, [string]$Set, [string]$Shot, [double]$Scale = 1, [int]$OpenTab = 0, [int]$Scroll = 0)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName PresentationFramework, PresentationCore, WindowsBase, System.Windows.Forms
$root = Split-Path $PSScriptRoot
$home_ = Join-Path $env:LOCALAPPDATA 'victory'
$file = Join-Path $home_ 'panel.json'
[void](New-Item -ItemType Directory -Force $home_)
$pt = if ($env:VICTORY_PANEL_LANG) { $env:VICTORY_PANEL_LANG -eq 'pt' } else { 'pt' -in (Get-UICulture).TwoLetterISOLanguageName, (Get-Culture).TwoLetterISOLanguageName }
function T([string]$a, [string]$b) { if ($pt) { $a } else { $b } }

# --- the PC
$cards = @(Get-CimInstance Win32_VideoController | Where-Object { $_.PNPDeviceID -like 'PCI*' } | ForEach-Object { $_.Name })
$screens = @([System.Windows.Forms.Screen]::AllScreens)
# Hardware GPU scheduling is off only when Windows says so (HwSchMode 1). Newer Windows leaves the value out while the
# setting is on, so a missing value is not "off"; Streamline still checks it at start and logs it when it is not.
$hags = (Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\GraphicsDrivers' -ErrorAction SilentlyContinue).HwSchMode -ne 1
# A release package has no NGX linked: DLSS goes through Streamline for every console.
$prebuilt = Test-Path (Join-Path $root 'target\release\PREBUILT')
# Lossless Scaling (Steam app 993090) generates frames outside the game, on any card.
$lossless = (Get-ItemProperty 'HKCU:\Software\Valve\Steam\Apps\993090' -ErrorAction SilentlyContinue).Installed -eq 1
. (Join-Path $PSScriptRoot 'folders.ps1')
. (Join-Path $PSScriptRoot 'gpu-arch.ps1')
# Adapter names to their PnP ids (Get-FgCard).
$script:cardPnp = @{}
Get-CimInstance Win32_VideoController | Where-Object { $_.PNPDeviceID -like 'PCI*' } | ForEach-Object { $script:cardPnp[$_.Name] = $_.PNPDeviceID }
. (Join-Path $PSScriptRoot 'memcheck.ps1')
. (Join-Path $PSScriptRoot 'larp.ps1')
. (Join-Path $PSScriptRoot 'trusted-path.ps1')
function Local([string]$name) { Local-Get $name }
function Find-Sdk {
    @((Join-Path $root 'nvidia-sdk\Streamline\bin\x64'), (Join-Path $home_ 'nvidia-sdk\Streamline\bin\x64')) |
        Where-Object { Test-Path (Join-Path $_ 'sl.dlss.dll') } | Select-Object -First 1
}
$sdk = Find-Sdk
# Starts the elevated recorder. Returns $null, or the text that tells the player why nothing will be recorded (the game
# then runs unmeasured). The recorder refuses a folder that already exists, and it runs hidden and elevated, so the panel
# checks first and says so itself; a refusal of Windows' question is written to measure-status.txt for the launcher's sake.
function Start-Recorder([string]$folder, [string[]]$arg) {
    foreach ($name in 'measure.ps1', 'trusted-path.ps1', 'measure-timing.ps1') {
        $why = Test-TrustedExecutable (Join-Path $PSScriptRoot $name)
        if ($why) {
            return (T "Medição NÃO gravada: os scripts de medição rodam como administrador e não podem ficar onde um usuário comum os altere ($why). Instale o launcher numa pasta protegida (como C:\Program Files) ou restrinja as permissões da pasta scripts a administradores. O jogo abre sem medir." "Measurement NOT recorded: the measure scripts run as administrator and cannot sit where an ordinary user can modify them ($why). Install the launcher in an admin-protected folder (such as C:\Program Files) or restrict the scripts folder to administrators. The game opens unmeasured.")
        }
    }
    if (Test-Path -LiteralPath $folder) {
        return (T "Medição NÃO gravada: a pasta de resultados já existe ($folder). O jogo abre sem medir; tente de novo." "Measurement NOT recorded: the results folder already exists ($folder). The game opens unmeasured; try again.")
    }
    $psExe = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
    try { Start-Process -FilePath $psExe -Verb RunAs -WindowStyle Hidden -ArgumentList $arg -ErrorAction Stop }
    catch {
        [void](New-Item -ItemType Directory -Force -Path $folder)
        Set-Content -LiteralPath (Join-Path $folder 'measure-status.txt') -Value 'CANCELLED: Windows did not give administrator rights; nothing was recorded'
        return (T 'Medição NÃO gravada: o Windows não deu permissão de administrador. O jogo abre sem medir.' 'Measurement NOT recorded: Windows did not give administrator rights. The game opens unmeasured.')
    }
    $null
}

# PresentMon, for the "Measure" switch: the newest PresentMon*.exe of the first folder that has one that is safe to run
# with administrator rights (the capture helper's folder too). One that an ordinary user can rewrite is refused and
# named in $script:presentMonRefused: elevating it would give that user administrator rights.
$script:presentMonRefused = $null
function Find-PresentMon {
    $dirs = @((Local 'VICTORY_PRESENTMON_DIR'), (Join-Path $home_ 'tools\presentmon'), (Join-Path $root 'tools\presentmon'), 'D:\VIctory-data\tools\presentmon', (Join-Path $env:ProgramFiles 'PresentMon')) | Where-Object { $_ }
    $script:presentMonRefused = $null
    foreach ($d in $dirs) {
        $f = Get-ChildItem -LiteralPath $d -Filter 'PresentMon*.exe' -File -ErrorAction SilentlyContinue | Sort-Object { [regex]::Replace($_.Name, '\d+', { param($m) $m.Value.PadLeft(6, '0') }) } | Select-Object -Last 1
        if (-not $f) { continue }
        $why = Test-TrustedExecutable $f.FullName
        if (-not $why) { return $f.FullName }
        if (-not $script:presentMonRefused) { $script:presentMonRefused = $why }
    }
}
function Find-Xess {
    $dir = Local 'VICTORY_XESS_DIR'
    if ($dir) {
        if (-not [IO.Path]::IsPathRooted($dir)) { $dir = Join-Path $root $dir }
        return [IO.Path]::GetFullPath($dir)
    }
    Join-Path $root 'third_party\xess\bin'
}
function Test-XessFiles {
    $dir = Find-Xess
    if ($now.sr -eq 'xess' -and $now.dlss -ne 'off') {
        $srFile = Join-Path $dir 'libxess.dll'
        if (-not (Test-Path -LiteralPath $srFile -PathType Leaf)) { return $false }
        # State refreshes repeatedly. Reverify on file changes, not on every UI tick.
        $item = Get-Item -LiteralPath $srFile
        $key = "$($item.FullName)|$($item.Length)|$($item.LastWriteTimeUtc.Ticks)|$($item.CreationTimeUtc.Ticks)"
        if ($script:xessSrSignatureKey -ne $key) {
            $sig = Get-AuthenticodeSignature -LiteralPath $srFile
            $script:xessSrSignatureValid = $sig.Status -eq 'Valid' -and $sig.SignerCertificate.Subject -match 'CN=Intel Corporation(?:,|$)'
            $script:xessSrSignatureKey = $key
        }
        if (-not $script:xessSrSignatureValid) { return $false }
    }
    if ($now.fg -like 'xess*') {
        return (Test-Path -LiteralPath (Join-Path $dir 'libxess_fg.dll') -PathType Leaf) -and (Test-Path -LiteralPath (Join-Path $dir 'libxell.dll') -PathType Leaf)
    }
    $true
}
# A release package keeps data and cache under the player's profile; the launcher's own default is a developer's D: drive.
if ($prebuilt -and -not ($Print -or $Preset -or $Set -or $Shot)) {
    foreach ($f in $script:Folders) { if ($f.kind -in 'data', 'cache' -and -not (Local-Get $f.key)) { Local-Set $f.key (Folder-Default $f) } }
}

# --- the choices: id, tab, label, then value | name | what is known of it. The first value is the default, unless 'first' names another.
# A note starting with '!' is amber: not proven here. One starting with '$' says what the choice costs in frame rate.
# Tabs: 0 Imagem, 1 Desempenho, 2 Controles, 3 Experimental, 4 Diagnóstico, 5 Pastas (not made of options).
$script:fgNote = T '!Precisa de FPS de base alto e aumenta o atraso. Na RTX 50 é da NVIDIA; na RTX 30/40 é não oficial.' '!Needs a high base frame rate and raises latency. NVIDIA''s own on RTX 50; unofficial on RTX 30/40.'
$options = @(
    @{ id = 'engine'; tab = 0; label = (T 'Motor' 'Engine'); values = @(
        @('victory', 'VIctory', (T 'O motor padrão deste launcher.' 'This launcher''s default engine.')),
        @('larp', 'Larp', (T 'Fork comunitário (CNF), instalado e atualizado pelo GitHub. Usa o console abaixo e o seu próprio options.ini.' 'Community fork (CNF), installed and updated from GitHub. Uses the console below and its own options.ini.'))) }
    @{ id = 'console'; tab = 0; label = (T 'Console' 'Console'); values = @(
        @('series-s', 'Series S', (T 'O perfil medido: o mais leve, cena em 1080p.' 'The measured profile: the lightest, a 1080p picture.')),
        @('series-x', 'Series X', (T '!Imagem maior e mais pesada. Pouco rodado nesta linha.' '!A bigger, heavier picture. Little run on this line.'))) }
    @{ id = 'res'; tab = 0; label = (T 'Resolução' 'Resolution'); values = @(
        @('1080', '1920×1080', (T 'A saída do Series S, esticada até a janela.' 'The Series S output, stretched to the window.')),
        @('1440', '2560×1440', (T '!Saída 1440p do Series X.' '!Series X at 1440p.')),
        @('3440x1440', '3440×1440', (T '!Ultrawide 21:9; a interface fica em 16:9 no meio.' '!Ultrawide 21:9; the interface stays 16:9 in the middle.')),
        @('5120x1440', '5120×1440', (T '!Super ultrawide 32:9.' '!Super ultrawide 32:9.')),
        @('4k', '3840×2160', (T '!A saída original do Series X: muito pesada.' '!The stock Series X output: very heavy.')),
        @('monitor-native', (T 'Monitor (1440p)' 'Monitor (1440p)'), (T 'A resolução física do monitor escolhido; somente altura 1440 e largura múltipla de 8 entre 2560 e 7680.' 'Physical resolution of the chosen monitor; only height 1440 and widths divisible by 8 from 2560 to 7680.'))) }
    @{ id = 'sr'; tab = 0; label = (T 'Reconstrução de imagem' 'Super resolution'); values = @(
        @('dlss', 'NVIDIA DLSS', (T 'O caminho NVIDIA original.' 'The original NVIDIA path.')),
        @('xess', 'Intel XeSS', (T '!XeSS SR independente da geração de quadros; requer libxess.dll oficial.' '!XeSS SR independent of frame generation; requires official libxess.dll.'))) }
    @{ id = 'dlss'; tab = 0; label = (T 'Modo de reconstrução' 'Super resolution mode'); values = @(
        @('performance', 'Performance', (T 'Metade da resolução por eixo. O padrão medido.' 'Half the size per axis. The measured default.')),
        @('balanced', 'Balanced', (T '59% da resolução por eixo.' '59% of the size per axis.')),
        @('quality', 'Quality', (T '$Mais nítido (67% por eixo) e mais pesado para a placa.' '$Sharper (67% per axis) and heavier for the card.')),
        @('dlaa', (T 'Nativo (DLAA/XeSS)' 'Native (DLAA/XeSS)'), (T '$Resolução cheia: o mais nítido e o mais pesado.' '$Full size: the sharpest and the heaviest.')),
        @('ultra', 'Ultra Perf', (T 'Um terço da resolução: o mais leve e o mais borrado.' 'A third of the size: the lightest and softest.')),
        @('off', (T 'Desligado' 'Off'), (T '$O FSR do próprio jogo: cerca de 7 ms por quadro mais lento.' '$The title''s own FSR: some 7 ms a frame slower.'))) }
    @{ id = 'model'; tab = 0; label = (T 'Modelo do DLSS' 'DLSS model'); values = @(
        @('', (T 'Padrão' 'Default'), (T 'O do launcher: M, o Transformer de segunda geração.' 'The launcher''s: M, the second generation transformer.')),
        @('e', 'E (CNN fast)', (T '!CNN, mais leve na placa em 4K. Sem comparação de imagem aqui.' '!CNN, lighter on the card at 4K. No picture comparison here yet.')),
        @('k', 'K', (T '!Transformer. Ainda sem comparação de imagem aqui.' '!Transformer. No picture comparison here yet.')),
        @('j', 'J', (T '!Transformer, mais estável e mais suave. Sem comparação aqui.' '!Transformer, steadier and softer. No comparison here.')),
        @('m', 'M', (T '!Segunda geração do Transformer. Sem comparação aqui.' '!Second generation transformer. No comparison here.')),
        @('l', 'L', (T '!Segunda geração, para Ultra Performance. Sem comparação aqui.' '!Second generation, for Ultra Performance. No comparison here.'))) }
    @{ id = 'mip'; tab = 0; label = (T 'Nitidez das texturas' 'Texture sharpness'); values = @(
        @('', (T 'Do jogo' 'The title''s'), (T 'As texturas leem no ajuste original do jogo.' 'Textures are read as the title sets them.')),
        @('auto', (T 'Pelo DLSS' 'By DLSS'), (T '!Texturas mais nítidas que o DLSS refina, pela escala do modo. Ainda sem comparação de imagem.' '!Sharper textures for DLSS to resolve, by the mode''s scale. No picture comparison yet.'))) }
    @{ id = 'aniso'; tab = 0; label = (T 'Filtro anisotrópico' 'Anisotropic filtering'); values = @(
        @('', (T 'Do jogo' 'The title''s'), (T 'Os filtros originais do jogo.' 'The title''s own filters.')),
        @('4', '4×', (T '!Texturas em ângulo (chão, paredes) mais nítidas. Sem prova e sem medida de custo.' '!Sharper textures at an angle (ground, walls). Unproven, cost not measured.')),
        @('8', '8×', (T '!Como 4×, com mais amostras. Sem prova.' '!Like 4×, with more samples. Unproven.')),
        @('16', '16×', (T '!O máximo. Sem prova; pode custar placa.' '!The most. Unproven; may cost card time.'))) }
    @{ id = 'light'; tab = 0; label = (T 'Luz indireta estimada' 'Light estimate'); values = @(
        @('1.5', (T 'Forte' 'Strong'), (T 'Perto do console em interiores.' 'Near the console indoors.')),
        @('1', (T 'Média' 'Medium'), (T 'Mais contraste.' 'More contrast.')), @('0.8', (T 'Fraca' 'Weak'), (T 'Interiores bem escuros.' 'Very dark indoors.'))) }
    @{ id = 'water'; tab = 0; label = (T 'Água' 'Water'); values = @(
        @('0', (T 'Desempenho' 'Performance'), (T 'Sem o passe de luz da água do jogo: mais FPS, água sem acabamento.' 'Without the title''s water light pass: more FPS, unfinished water.')),
        @('1', (T 'Completa' 'Full'), (T '!Liga a luz da água. Cerca de 15 ms a mais por quadro com água na tela. Visual ainda não confirmado; a primeira abertura recompila os shaders.' '!Turns the water light on. Some 15 ms more a frame with water on screen. Look not confirmed yet; the first start compiles the shaders again.'))) }
    @{ id = 'hdr'; tab = 0; label = 'HDR10'; values = @(
        @('', (T 'Desligado' 'Off'), 'SDR.'), @('1', (T 'Ligado' 'On'), (T '!O HDR do Windows precisa estar ligado.' '!Windows HDR has to be on.'))) }
    @{ id = 'screen'; tab = 0; label = (T 'Janela' 'Window'); values = @(
        @('1', 'Borderless', (T 'Sem borda, do tamanho do monitor escolhido.' 'No border, the size of the selected monitor.')),
        @('0', (T 'Janela' 'Windowed'), (T 'Janela normal.' 'A plain window.'))) }
    @{ id = 'monitor'; tab = 0; label = 'Monitor'; values = @(
        , @('', (T 'Principal' 'Primary'), (T 'O monitor principal do Windows.' 'The Windows primary monitor.'))) + @($screens | ForEach-Object {
            , @($_.DeviceName, $_.DeviceName.Replace('\\.\', ''), "$($_.Bounds.Width) × $($_.Bounds.Height)") }) }
    @{ id = 'vsync'; tab = 0; label = 'V-Sync'; values = @(
        @('0', (T 'Desligado' 'Off'), (T 'Apresentação como antes.' 'Present as before.')),
        @('1', (T 'Ligado' 'On'), (T 'Sincroniza com o monitor; pode aumentar a latência. Apenas sem geração de quadros.' 'Synchronizes with the monitor; may increase latency. Only without frame generation.'))) }
    @{ id = 'aspect'; tab = 0; label = (T 'Proporção' 'Shape'); values = @(
        @('1', (T 'Manter' 'Keep'), (T 'Imagem sem distorção; barras pretas se o monitor for mais largo.' 'No distortion; black bars where the screen is wider.')),
        @('0', (T 'Esticar' 'Stretch'), (T 'Enche a tela e distorce em monitor ultrawide.' 'Fills the screen and distorts on an ultrawide.'))) }
    @{ id = 'cap'; tab = 1; label = (T 'Limite de FPS' 'Frame rate cap'); values = @(
        @('16.667', '60', (T 'O ritmo medido.' 'The measured pace.')), @('33.333', '30', (T 'O ritmo do jogo no console.' 'The title''s own pace.')),
        @('8.333', '120', (T '!Sem ganho em cena pesada.' '!No gain in a heavy scene.'))) }
    @{ id = 'pacer'; tab = 1; label = (T 'Ritmo dos quadros' 'Frame pacing'); values = @(
        @('', 'Normal', (T 'Cada quadro aparece assim que fica pronto.' 'Each frame shows as soon as it is ready.')),
        @('1', (T 'Suavizado (+ atraso)' 'Smoothed (+ delay)'), (T '!Segura o quadro que ficou pronto cedo, para as esperas longas entre uma imagem e outra ficarem mais raras. Soma em média uns 7 ms ao atraso do controle; 1 quadro em 20 espera mais de 15 ms, no máximo meio quadro (até uns 30 ms). Fica parado com geração de quadros, Reflex ou V-Sync, e na gravação do Medir.' '!Holds a frame that is ready early, so long gaps between pictures get rarer. Adds about 7 ms of input delay on average; 1 frame in 20 waits over 15 ms, at most half a frame (up to about 30 ms). Stands down with frame generation, Reflex or V-Sync, and while Measure records.'))) }
    @{ id = 'fg'; tab = 1; label = (T 'Geração de quadros' 'Frame generation'); values = @(
        @('0', (T 'Desligada' 'Off'), (T 'Só quadros de verdade.' 'Rendered frames only.')),
        @('2', 'DLSS 2×', (T '$Dobra os quadros mostrados com o jogo em foco; a resposta do controle não melhora.' '$Shows twice the frames while the game has the focus; the response does not improve.')),
        @('3', 'DLSS 3×', $script:fgNote), @('4', 'DLSS 4×', $script:fgNote), @('5', 'DLSS 5×', $script:fgNote), @('6', 'DLSS 6×', $script:fgNote),
        @('xess', 'XeSS 2×', (T '!Intel XeSS-FG 3.0.2. Use XeSS SR ou DLSS via NGX. O Reflex fica desligado.' '!Intel XeSS-FG 3.0.2. Use XeSS SR or DLSS via NGX. Reflex is off.')),
        @('xess-adaptive', (T 'XeSS adaptativo' 'XeSS adaptive'), (T '!Modo adaptativo do SDK, experimental; mede os quadros efetivamente apresentados.' '!Experimental SDK adaptive mode; counts frames actually presented.'))) }
    @{ id = 'lsfg'; tab = 1; label = 'Lossless Scaling'; values = @(
        @('', (T 'Desligado' 'Off'), (T 'O jogo abre sozinho.' 'The game starts alone.')),
        @('1', (T 'Abrir junto' 'Start with the game'), (T '!App da Steam, pago. Gera 2× a 20× em qualquer placa; o atraso do controle aumenta.' '!A paid Steam app. Makes 2× to 20× on any card; the controller delay grows.'))) }
    @{ id = 'xessui'; tab = 1; label = (T 'HUD com XeSS-FG' 'HUD with XeSS-FG'); values = @(
        @('auto', (T 'Automático' 'Automatic'), (T 'O caminho seguro do SDK.' 'The SDK safe path.')),
        @('interpolate', (T 'Interpolar HUD' 'Interpolate HUD'), (T '!Pode causar artefatos na interface.' '!May cause HUD artifacts.'))) }
    @{ id = 'xessdefer'; tab = 3; label = (T 'XeSS: marcação adiada' 'XeSS: deferred tagging'); values = @(
        @('0', (T 'Desligada' 'Off'), (T 'Caminho padrão.' 'Default path.')),
        @('1', (T 'Ligada' 'On'), (T '!Experimental; somente com XeSS-FG.' '!Experimental; only with XeSS-FG.'))) }
    @{ id = 'fgui'; tab = 1; label = (T 'Interface com geração de quadros' 'Interface with frame generation'); values = @(
        @('1', (T 'Tamanho da tela' 'Screen size'), (T 'A interface é redesenhada no tamanho da tela: sem aviso de tamanho.' 'The interface is drawn again at screen size: no size warning.')),
        @('0', (T 'Do jogo' 'The title''s'), (T '!A interface fica no tamanho do jogo; o DLSS pode reclamar.' '!The interface keeps the title''s size; DLSS may complain.'))) }
    @{ id = 'lod'; tab = 1; label = (T 'Detalhe ao longe' 'Far detail'); values = @(
        @('1', (T 'Cheio' 'Full'), (T '$A distância do próprio jogo: mais geometria ao longe, mais placa.' '$The title''s own distance: more far geometry, more of the card.')),
        @('0.3', (T 'Curto' 'Short'), (T 'Cerca de 1,6 ms a menos no p95 que Metade.' 'Some 1.6 ms less at p95 than Half.')),
        @('0.5', (T 'Metade' 'Half'), (T 'Cerca de 3 ms a menos por quadro que o jogo cheio.' 'Some 3 ms a frame less than the full title.')),
        @('0.75', '75%', (T 'Entre os dois.' 'In between.'))) }
    @{ id = 'card'; tab = 1; label = (T 'Placa de vídeo' 'Graphics card'); values = @(
        , @('', (T 'Automática' 'Automatic'), (T 'A primeira que o Windows lista.' 'The first one Windows lists.'))) + @($cards | ForEach-Object {
            , @($_, ($_ -replace 'NVIDIA GeForce |\(TM\)|AMD Radeon RX ', ''), $_) }) }
    @{ id = 'prompts'; tab = 2; label = (T 'Botões nos avisos da tela' 'Buttons in on-screen prompts'); values = @(
        @('auto', (T 'Automático' 'Automatic'), (T 'Os avisos mostram os botões do aparelho que você usou por último: teclado, Xbox ou PlayStation.' 'The prompts show the buttons of the device you used last: keyboard, Xbox or PlayStation.')),
        @('xbox', 'Xbox', (T 'Sempre A B X Y (os ícones do próprio jogo).' 'Always A B X Y (the title''s own icons).')),
        @('ps', 'PlayStation', (T 'Sempre ✕ ○ □ △.' 'Always ✕ ○ □ △.')),
        @('keys', (T 'Teclado' 'Keyboard'), (T 'Sempre as teclas escolhidas abaixo e o mouse.' 'Always the keys chosen below, and the mouse.'))) }
    @{ id = 'mouse'; tab = 2; label = (T 'Mouse na câmera' 'Mouse look'); values = @(
        @('1', (T 'Ligado' 'On'), (T 'O mouse vira a câmera. Botão esquerdo = RT, direito = LT, do meio = R3, roda = setas cima e baixo. Alt solta o cursor.' 'The mouse turns the camera. Left button = RT, right = LT, middle = R3, wheel = d-pad up and down. Alt frees the cursor.')),
        @('0', (T 'Desligado' 'Off'), (T 'O mouse fica livre; a câmera só mexe pelas teclas ou pelo controle.' 'The mouse stays free; the camera moves only by keys or the pad.'))) }
    @{ id = 'sens'; tab = 2; first = '3'; label = (T 'Sensibilidade' 'Sensitivity'); values = @(
        @('1', '1', (T 'Lenta. No jogo, F1 muda na hora.' 'Slow. In the game, F1 changes it at once.')), @('2', '2', (T 'No jogo, F1 muda na hora.' 'In the game, F1 changes it at once.')), @('3', '3', (T 'O padrão. No jogo, F1 muda na hora.' 'The default. In the game, F1 changes it at once.')), @('4', '4', (T 'No jogo, F1 muda na hora.' 'In the game, F1 changes it at once.')), @('5', '5', (T 'Rápida. No jogo, F1 muda na hora.' 'Fast. In the game, F1 changes it at once.'))) }
    @{ id = 'inverty'; tab = 2; label = (T 'Inverter eixo Y do mouse' 'Invert mouse Y'); values = @(@('', (T 'Não' 'No'), (T 'Mouse para cima olha para cima.' 'Mouse up looks up.')), @('1', (T 'Sim' 'Yes'), (T 'Mouse para cima olha para baixo.' 'Mouse up looks down.'))) }
    @{ id = 'rt'; tab = 3; label = 'Ray tracing'; values = @(
        @('0', (T 'Desligado' 'Off'), (T 'Uma estimativa faz a luz indireta.' 'An estimate stands in for the indirect light.')),
        @('1', (T 'Do jogo' 'The title''s'), (T '!Lento, e interiores saem escuros.' '!Slow, and interiors come out dark.')),
        @('native', (T 'Nativo' 'Native'), (T '!Nunca testado de ponta a ponta: pode fechar o jogo.' '!Never run end to end: may end the game.'))) }
    @{ id = 'reflex'; tab = 3; label = 'NVIDIA Reflex'; values = @(
        @('', (T 'Desligado' 'Off'), ''), @('on', (T 'Ligado' 'On'), (T '!Deixa os quadros irregulares. Precisa do DLSS pelo Streamline (Series X).' '!Makes the frames uneven. Needs DLSS through Streamline (Series X).')),
        @('boost', 'Boost', (T '!O mesmo, mais o modo Boost: medido, 1 em cada 20 quadros sai 7 ms mais lento.' '!The same, plus Boost: measured, 1 frame in 20 comes 7 ms later.'))) }
    @{ id = 'tudo'; tab = 3; label = (T 'Conjunto não rodado' 'Not-yet-run set'); values = @(
        @('', (T 'Desligado' 'Off'), (T 'Só o que já foi medido.' 'Only what has been measured.')),
        @('1', (T 'Ligado' 'On'), (T '!Tudo o que foi compilado e ainda não rodou no jogo, junto. Se algo quebrar, não se sabe qual.' '!All that was compiled and not yet run in the game, together. If something breaks, which one is unknown.'))) }
    @{ id = 'fps'; tab = 4; label = (T 'Contador de FPS' 'FPS counter'); values = @(
        @('2', (T 'Translúcido' 'Clear'), (T 'Só o número, no canto superior direito.' 'Only the number, in the top right corner.')),
        @('1', (T 'Caixa' 'Box'), (T 'Caixa preta à esquerda, com o que está carregando.' 'A black box at the left, with what is loading.')),
        @('0', (T 'Desligado' 'Off'), (T 'F3 ainda abre o painel completo.' 'F3 still opens the full panel.'))) }
    @{ id = 'stats'; tab = 4; label = (T 'Painel de números' 'Numbers panel'); values = @(
        @('', (T 'Escondido' 'Hidden'), (T 'F3 abre e fecha durante o jogo.' 'F3 opens and closes it in the game.')),
        @('1', (T 'Aberto' 'Open'), (T 'Os números da corrida sobre a imagem desde o começo.' 'The run''s numbers over the picture from the start.'))) }
    @{ id = 'measure'; tab = 4; label = (T 'Medir' 'Measure'); values = @(
        @('', (T 'Desligado' 'Off'), (T 'Nada é gravado.' 'Nothing is recorded.')),
        @('1', (T 'Gravar quadros' 'Record frames'), (T 'O Windows pede permissão de administrador ao jogar. O PresentMon grava os quadros e, ao fechar o jogo, a pasta com o CSV e o resumo abre para você enviar.' 'Windows asks for administrator rights when you play. PresentMon records the frames and, when the game closes, the folder with the CSV and the summary opens for you to send.'))) }
    @{ id = 'log'; tab = 4; label = (T 'Janela de log' 'Log window'); values = @(
        @('1', (T 'Mostrar' 'Show'), (T 'Terminal com cores: FPS e avisos ao vivo.' 'A coloured terminal: frame rate and warnings.')), @('0', (T 'Minimizada' 'Minimised'), (T 'O terminal abre minimizado.' 'The terminal opens minimised.'))) }
)
$tabNames = (T 'Imagem' 'Picture'), (T 'Desempenho' 'Performance'), (T 'Controles' 'Controls'), (T 'Experimental' 'Experimental'), (T 'Diagnóstico' 'Diagnostics'), (T 'Pastas' 'Folders')
$tabIntro = '', '', (T 'Teclado, mouse e controle (Xbox, DualShock 4 e DualSense por USB) são reconhecidos sozinhos, sem nada para ligar: os avisos da tela seguem o último aparelho usado. O controle usa o desenho de botões do console. Estas escolhas valem na próxima partida; com o jogo aberto, F1 mostra as mesmas teclas e muda na hora.' 'Keyboard, mouse and pad (Xbox, DualShock 4 and DualSense over USB) are found by themselves, nothing to switch on: the on-screen prompts follow the device used last. The pad uses the console''s button layout. These choices apply at the next game start; with the game open, F1 shows the same keys and changes them at once.'), (T 'Sem prova nesta linha: podem piorar a imagem, perder desempenho ou fechar o jogo.' 'Not proven on this line: they may worsen the picture, cost frames or end the game.'),
    (T 'Para achar defeitos e medir. Não mudam a imagem.' 'To find faults and measure. They do not change the picture.'),
    (T 'As pastas podem ser trocadas quando quiser. Trocar uma pasta não apaga nada.' 'You can change the folders any time. Changing a folder deletes nothing.')
# One plain line for each choice: it shows when the pointer rests on the row.
$tips = @{
    engine = (T 'Qual motor roda o jogo. VIctory é o padrão deste launcher; Larp é o fork comunitário (CNF).' 'Which engine runs the game. VIctory is this launcher''s default; Larp is the community fork (CNF).')
    console = (T 'Qual console o jogo imita. O Series S é o mais leve e o mais testado.' 'Which console the game imitates. Series S is the lightest and the most tested.')
    res = (T 'Tamanho da imagem de saída. No Series S só existe 1080p.' 'Size of the output picture. Series S only has 1080p.')
    sr = (T 'Escolha o reconstrutor de imagem independentemente da geração de quadros.' 'Choose the image reconstruction provider independently of frame generation.')
    dlss = (T 'Controla a resolução interna. O provedor escolhido reconstrói a imagem.' 'Controls the internal resolution. The chosen provider reconstructs the image.')
    model = (T 'Versão da IA do DLSS. Deixe em Padrão se não tiver certeza.' 'Version of the DLSS AI. Leave it on Default if unsure.')
    mip = (T 'Deixa as texturas mais nítidas quando o DLSS está ligado. Experimental.' 'Sharper textures when DLSS is on. Experimental.')
    aniso = (T 'Melhora texturas vistas de lado, como o chão. Experimental.' 'Improves textures seen from the side, like the ground. Experimental.')
    light = (T 'Quão clara é a luz que rebate dentro dos prédios.' 'How bright the bounced light is indoors.')
    hdr = (T 'Cores e brilho de HDR. Só ligue se o HDR do Windows estiver ligado.' 'HDR colours and brightness. Only turn on if Windows HDR is on.')
    screen = (T 'Tela cheia sem borda, ou uma janela comum.' 'Full screen with no border, or a plain window.')
    monitor = (T 'Monitor usado pela janela e pelo HDR na próxima partida.' 'Monitor used by the window and HDR on the next start.')
    vsync = (T 'Sincronização vertical na próxima partida; indisponível com geração de quadros.' 'Vertical sync on the next start; unavailable with frame generation.')
    aspect = (T 'Manter evita imagem esticada em monitor largo (aparecem barras pretas).' 'Keep avoids a stretched picture on a wide monitor (black bars show).')
    cap = (T 'Máximo de quadros por segundo. 60 é o ritmo medido.' 'Most frames a second. 60 is the measured pace.')
    pacer = (T 'Segura quadros adiantados: menos esperas longas. Soma atraso ao controle.' 'Holds early frames: fewer long gaps. Adds input delay.')
    fg = (T 'Cria quadros extras com DLSS FG ou XeSS-FG. Não melhora a resposta do controle.' 'Makes extra frames with DLSS FG or XeSS-FG. Does not improve control response.')
    fgui = (T 'Como a interface é desenhada com a geração de quadros ligada.' 'How the interface is drawn with frame generation on.')
    xessui = (T 'Auto preserva os planos de interface quando disponíveis; interpolar desativa essa composição.' 'Auto preserves UI planes when available; interpolate disables that composition.')
    xessdefer = (T 'Marcação adiada dos recursos privados compatíveis; experimental.' 'Deferred tagging of compatible private resources; experimental.')
    lod = (T 'Até onde o jogo desenha coisas distantes. Mais curto dá mais FPS.' 'How far the game draws distant things. Shorter gives more FPS.')
    card = (T 'Qual placa de vídeo roda o jogo. Automática serve para quase todos.' 'Which graphics card runs the game. Automatic suits almost everyone.')
    prompts = (T 'Quais botões aparecem nos avisos da tela. Automático segue o aparelho usado por último.' 'Which buttons show in on-screen prompts. Automatic follows the device used last.')
    mouse = (T 'Usar o mouse para mexer a câmera.' 'Use the mouse to move the camera.')
    sens = (T 'Velocidade da câmera com o mouse.' 'Camera speed with the mouse.')
    inverty = (T 'Inverte cima e baixo na câmera.' 'Swaps up and down on the camera.')
    rt = (T 'Ray tracing do jogo. Ainda não funciona direito: deixe desligado.' 'The game''s ray tracing. It does not work properly yet: leave it off.')
    lsfg = (T 'Abre o Lossless Scaling com o jogo. No app, escolha o modo e aperte Ctrl+Alt+S com o jogo em foco.' 'Starts Lossless Scaling with the game. In the app, pick the mode and press Ctrl+Alt+S with the game in focus.')
    reflex = (T 'Reduz o atraso entre o controle e a tela, mas deixa os quadros irregulares. Desligado é mais fluido.' 'Cuts the delay between the controller and the screen, but makes the frames uneven. Off is smoother.')
    tudo = (T 'Liga de uma vez tudo o que ainda não foi testado. Só para quem quer ajudar a testar.' 'Turns on everything not yet tested, together. Only for those who want to help test.')
    fps = (T 'Mostra quantos quadros por segundo o jogo faz.' 'Shows how many frames a second the game makes.')
    measure = (T 'Grava o tempo de cada quadro com o PresentMon e guarda um CSV para você enviar.' 'Records the time of each frame with PresentMon and keeps a CSV for you to send.')
    stats = (T 'Mostra números técnicos sobre a imagem. F3 abre e fecha dentro do jogo.' 'Shows technical numbers over the picture. F3 opens and closes it in the game.')
    log = (T 'Mostrar abre uma janela com as mensagens do jogo. Minimizada deixa a janela na barra de tarefas. As mensagens são guardadas nos dois casos.' 'Show opens a window with the game''s messages. Minimised keeps the window in the taskbar. The messages are kept either way.')
}
function Def($o) { if ($o.first) { $o.first } else { $o.values[0][0] } }
# A preset is the default of every picture and speed choice, then its own changes. The card, window, HDR and controls stay as they are.
$presetIds = 'console', 'res', 'sr', 'dlss', 'model', 'water', 'mip', 'aniso', 'light', 'cap', 'fg', 'fgui', 'xessui', 'xessdefer', 'lod', 'rt', 'reflex', 'tudo'
function PresetSet([hashtable]$over) {
    $h = @{}
    foreach ($o in $options) { if ($o.id -in $presetIds) { $h[$o.id] = Def $o } }
    foreach ($k in $over.Keys) { $h[$k] = $over[$k] }
    $h
}
$presets = @(
    @{ id = 'padrao'; name = (T 'Padrão' 'Default'); note = (T 'Series S, DLSS Performance, detalhe cheio ao longe' 'Series S, DLSS Performance, full far detail'); set = (PresetSet @{}) }
    @{ id = 'qualidade'; name = (T 'Qualidade' 'Quality'); note = (T '!DLSS Quality, detalhe cheio ao longe, texturas mais nítidas (sem prova ainda): mais pesado' '!DLSS Quality, full far detail, sharper textures (unproven): heavier'); set = (PresetSet @{ dlss = 'quality'; water = '1'; lod = '1'; mip = 'auto'; aniso = '16' }) }
    @{ id = 'desempenho'; name = (T 'Desempenho' 'Performance'); note = (T 'O padrão com geração de quadros 2× (RTX 40 ou mais nova)' 'The default with 2× frame generation (RTX 40 or newer)'); set = (PresetSet @{ fg = '2' }) }
    @{ id = 'ultrawide'; name = 'Ultrawide'; note = (T 'Series X em 21:9 de verdade: cerca de 21 fps' 'Series X at a true 21:9: some 21 fps'); set = (PresetSet @{ console = 'series-x'; res = '3440x1440' }) }
)

$now = @{}
foreach ($o in $options) { $now[$o.id] = Def $o }
$script:larpVersion = 'latest'
$fresh = $Preset -or $Set -or $Shot   # a dry run or a picture of the window starts from the defaults, not from the saved choices
if (-not $fresh -and (Test-Path $file)) {
    try {
        $saved = Get-Content $file -Raw -Encoding UTF8 | ConvertFrom-Json
        foreach ($o in $options) { $v = $saved.($o.id); if ($null -ne $v -and @($o.values | ForEach-Object { $_[0] }) -contains "$v") { $now[$o.id] = "$v" } }
        if ($saved._zoom -ge 1 -and $saved._zoom -le 3) { $now._zoom = [double]$saved._zoom }
        if ($saved._larpVersion -and (Test-LarpSafeTag ("$($saved._larpVersion)".Trim()))) { $script:larpVersion = "$($saved._larpVersion)".Trim() }
    } catch { }
}
if ($Preset) {
    $pr = @($presets | Where-Object { $_.id -eq $Preset })[0]
    if (-not $pr) { throw "-Preset: one of $(($presets | ForEach-Object { $_.id }) -join ', ')" }
    foreach ($k in $pr.set.Keys) { $now[$k] = $pr.set[$k] }
}
if ($Set) {
    foreach ($kv in $Set -split ',') {
        $k, $v = $kv -split '=', 2
        $o = @($options | Where-Object { $_.id -eq $k.Trim() })[0]
        if (-not $o) { throw "-Set: no choice named '$k'" }
        if (@($o.values | ForEach-Object { $_[0] }) -notcontains $v) { throw "-Set: '$v' is not a value of '$k'" }
        $now[$o.id] = $v
    }
}

# --- the controls file: the Controles tab's four choices and the keyboard's keys (the header says who else reads and writes it).
# The keys are those of crates\victory-gpu\src\keybinds.rs (BINDS: variable and default), grouped for the screen.
$controlsFile = if ($env:VICTORY_CONTROLS_FILE) { $env:VICTORY_CONTROLS_FILE } else { Join-Path $home_ 'controls.txt' }
$controlVars = @{ prompts = 'VICTORY_PROMPTS'; mouse = 'VICTORY_MOUSE'; sens = 'VICTORY_MOUSE_SENS'; inverty = 'VICTORY_MOUSE_INVERT_Y' }
$keyGroups = (T 'Andar (analógico esquerdo)' 'Move (left stick)'), (T 'Câmera (analógico direito)' 'Camera (right stick)'), (T 'Botões' 'Buttons'), (T 'Direcional (setas)' 'D-pad'), (T 'Menus' 'Menus')
$up, $down, $left, $right = (T 'Cima' 'Up'), (T 'Baixo' 'Down'), (T 'Esquerda' 'Left'), (T 'Direita' 'Right')
$keyDefs = @(
    @{ v = 'VICTORY_KEY_LS_UP'; d = 0x57; g = 0; l = $up }, @{ v = 'VICTORY_KEY_LS_DOWN'; d = 0x53; g = 0; l = $down }
    @{ v = 'VICTORY_KEY_LS_LEFT'; d = 0x41; g = 0; l = $left }, @{ v = 'VICTORY_KEY_LS_RIGHT'; d = 0x44; g = 0; l = $right }
    @{ v = 'VICTORY_KEY_RS_UP'; d = 0x49; g = 1; l = $up }, @{ v = 'VICTORY_KEY_RS_DOWN'; d = 0x4B; g = 1; l = $down }
    @{ v = 'VICTORY_KEY_RS_LEFT'; d = 0x4A; g = 1; l = $left }, @{ v = 'VICTORY_KEY_RS_RIGHT'; d = 0x4C; g = 1; l = $right }
    @{ v = 'VICTORY_KEY_A'; d = 0x0D; g = 2; l = (T 'A (confirmar)' 'A (confirm)') }, @{ v = 'VICTORY_KEY_B'; d = 0x08; g = 2; l = (T 'B (voltar)' 'B (back)') }
    @{ v = 'VICTORY_KEY_X'; d = 0x20; g = 2; l = 'X' }, @{ v = 'VICTORY_KEY_Y'; d = 0x46; g = 2; l = 'Y' }
    @{ v = 'VICTORY_KEY_LB'; d = 0x51; g = 2; l = (T 'LB (ombro esquerdo)' 'LB (left bumper)') }, @{ v = 'VICTORY_KEY_RB'; d = 0x45; g = 2; l = (T 'RB (ombro direito)' 'RB (right bumper)') }
    @{ v = 'VICTORY_KEY_LT'; d = 0x5A; g = 2; l = (T 'LT (gatilho esquerdo)' 'LT (left trigger)') }, @{ v = 'VICTORY_KEY_RT'; d = 0x43; g = 2; l = (T 'RT (gatilho direito)' 'RT (right trigger)') }
    @{ v = 'VICTORY_KEY_LS'; d = 0xA2; g = 2; l = (T 'L3 (clique do analógico esquerdo)' 'L3 (left stick click)') }, @{ v = 'VICTORY_KEY_RS'; d = 0x56; g = 2; l = (T 'R3 (clique do analógico direito)' 'R3 (right stick click)') }
    @{ v = 'VICTORY_KEY_DPAD_UP'; d = 0x26; g = 3; l = $up }, @{ v = 'VICTORY_KEY_DPAD_DOWN'; d = 0x28; g = 3; l = $down }
    @{ v = 'VICTORY_KEY_DPAD_LEFT'; d = 0x25; g = 3; l = $left }, @{ v = 'VICTORY_KEY_DPAD_RIGHT'; d = 0x27; g = 3; l = $right }
    @{ v = 'VICTORY_KEY_MENU'; d = 0x1B; g = 4; l = (T 'Menu / pausa (Start)' 'Menu / pause (Start)') }, @{ v = 'VICTORY_KEY_VIEW'; d = 0x09; g = 4; l = (T 'Ver / mapa (Back)' 'View / map (Back)') }
)
$keys = @{}
foreach ($d in $keyDefs) { $keys[$d.v] = $d.d }
# A key can be used when the game's input reports it: no mouse buttons, no side-less Shift/Ctrl/Alt, and not F1 or F3 (the game's menu and panel).
function Key-Usable([int]$vk) { $vk -ge 8 -and $vk -le 254 -and $vk -notin 16, 17, 18, 112, 114 }
function Key-Name([int]$vk) {
    $n = @{ 8 = 'Backspace'; 9 = 'Tab'; 13 = 'Enter'; 19 = 'Pause'; 20 = 'Caps Lock'; 27 = 'Esc'; 32 = (T 'Espaço' 'Space'); 33 = 'Page Up'; 34 = 'Page Down'; 35 = 'End'; 36 = 'Home'
        37 = (T '← Esquerda' '← Left'); 38 = (T '↑ Cima' '↑ Up'); 39 = (T '→ Direita' '→ Right'); 40 = (T '↓ Baixo' '↓ Down'); 44 = 'Print Screen'; 45 = 'Insert'; 46 = 'Delete'
        91 = (T 'Windows esq.' 'Left Windows'); 92 = (T 'Windows dir.' 'Right Windows'); 93 = (T 'Menu de contexto' 'Menu key'); 106 = 'Num *'; 107 = 'Num +'; 109 = 'Num -'; 110 = 'Num .'; 111 = 'Num /'
        144 = 'Num Lock'; 145 = 'Scroll Lock'; 160 = (T 'Shift esq.' 'Left Shift'); 161 = (T 'Shift dir.' 'Right Shift'); 162 = (T 'Ctrl esq.' 'Left Ctrl'); 163 = (T 'Ctrl dir.' 'Right Ctrl')
        164 = (T 'Alt esq.' 'Left Alt'); 165 = (T 'Alt dir.' 'Right Alt'); 186 = ';'; 187 = '='; 188 = ','; 189 = '-'; 190 = '.'; 191 = '/'; 192 = '`'; 219 = '['; 220 = '\'; 221 = ']'; 222 = "'" }
    if ($n.ContainsKey($vk)) { return $n[$vk] }
    if (($vk -ge 48 -and $vk -le 57) -or ($vk -ge 65 -and $vk -le 90)) { return [string][char]$vk }
    if ($vk -ge 96 -and $vk -le 105) { return 'Num ' + ($vk - 96) }
    if ($vk -ge 112 -and $vk -le 135) { return 'F' + ($vk - 111) }
    '0x{0:X2}' -f $vk
}
# The virtual key of a WPF key event, with the side of Shift, Ctrl and Alt (the game reports the sides, not the plain ones).
function Key-ToVk($e) {
    $k = if ($e.Key -eq 'System') { $e.SystemKey } elseif ($e.Key -eq 'ImeProcessed') { $e.ImeProcessedKey } else { $e.Key }
    switch ("$k") {
        'LeftShift' { 160 } 'RightShift' { 161 } 'LeftCtrl' { 162 } 'RightCtrl' { 163 } 'LeftAlt' { 164 } 'RightAlt' { 165 }
        default { [Windows.Input.KeyInterop]::VirtualKeyFromKey($k) }
    }
}
function Read-Controls {
    foreach ($line in Get-Content -LiteralPath $controlsFile -Encoding UTF8) {
        if ($line -notmatch '^\s*(VICTORY_[A-Z0-9_]+)\s*=\s*(.*?)\s*$') { continue }
        $var, $val = $Matches[1], $Matches[2]
        if ($keys.ContainsKey($var)) {
            $vk = if ($val -match '^0[xX]([0-9A-Fa-f]{1,2})$') { [Convert]::ToInt32($Matches[1], 16) } elseif ($val -match '^[A-Za-z0-9]$') { [int][char]$val.ToUpper() } else { 0 }
            if (Key-Usable $vk) { $keys[$var] = $vk }
        } else {
            $id = @($controlVars.Keys | Where-Object { $controlVars[$_] -eq $var })[0]
            $o = @($options | Where-Object { $_.id -eq $id })[0]
            if ($o -and (@($o.values | ForEach-Object { $_[0] }) -contains $val)) { $now[$id] = $val }
        }
    }
}
if (($env:VICTORY_CONTROLS_FILE -or -not $fresh) -and (Test-Path -LiteralPath $controlsFile)) {
    # a controls file exists: what it does not list is the default (the old panel.json values only carry over until the first one is written)
    foreach ($id in $controlVars.Keys) { $o = @($options | Where-Object { $_.id -eq $id })[0]; $now[$id] = Def $o }
    try { Read-Controls } catch { }
}
# Writes the controls file as the game reads it: a line for each key off its default and each choice off the launcher's default.
function Write-Controls {
    if ($Print -or $Preset -or $Set -or $Shot) { return }
    $l = @('# Controls: written by the launcher''s Controles tab and the F1 menu. A control not listed has its default.')
    foreach ($d in $keyDefs) { if ($keys[$d.v] -ne $d.d) { $l += ('{0}=0x{1:X2}' -f $d.v, $keys[$d.v]) } }
    foreach ($o in $options) { $var = $controlVars[$o.id]; if ($var -and $now[$o.id] -ne (Def $o)) { $l += "$var=$($now[$o.id])" } }
    [IO.File]::WriteAllText($controlsFile, (($l -join [Environment]::NewLine) + [Environment]::NewLine), (New-Object Text.UTF8Encoding $false))
}

# Why a value cannot be picked now ('' : it can).
function Why([string]$id, [string]$v) {
    $card = if ($now.card) { $now.card } else { @($cards | Where-Object { $_ -like 'NVIDIA*' }) + $cards | Select-Object -First 1 }
    $rtx = $card -match 'RTX'
    $x = $now.console -eq 'series-x'
    switch ($id) {
        'res' {
            if ($x -and $v -eq '1080') { return (T 'O Series X não tem saída 1080p.' 'Series X has no 1080p output.') }
            if (-not $x -and $v -ne '1080') { return (T 'Só no Series X.' 'Series X only.') }
            if ($v -eq 'monitor-native') {
                $m = if ($now.monitor) { $screens | Where-Object DeviceName -eq $now.monitor | Select-Object -First 1 } else { [System.Windows.Forms.Screen]::PrimaryScreen }
                if (-not $m -or $m.Bounds.Height -ne 1440 -or $m.Bounds.Width -lt 2560 -or $m.Bounds.Width -gt 7680 -or $m.Bounds.Width % 8 -ne 0) {
                    return (T 'O monitor precisa de uma resolução 1440p compatível.' 'The monitor needs a supported 1440p resolution.')
                }
                if ($now.fg -like 'xess*' -and $now.sr -ne 'xess') { return (T 'Use XeSS SR neste modo.' 'Use XeSS SR in this mode.') }
            }
        }
        'vsync' { if ($v -eq '1' -and $now.fg -ne '0') { return (T 'Indisponível com geração de quadros.' 'Unavailable with frame generation.') } }
        'dlss' { if ($v -ne 'off' -and -not $rtx) { return (T 'Precisa de uma NVIDIA RTX.' 'Needs an NVIDIA RTX.') }
            if ($v -eq 'ultra' -and $x) { return (T 'Só no Series S.' 'Series S only.') } }
        'model' { if ($now.sr -eq 'xess') { return (T 'Ajuste exclusivo do DLSS.' 'DLSS-only setting.') }; if ($v -and $now.dlss -eq 'off') { return (T 'Com o DLSS ligado.' 'With DLSS on.') } }
        'fg' {
            if ($v -eq '0') { return '' }
            if ($v -like 'xess*') {
                if ($prebuilt -and $now.sr -ne 'xess') { return (T 'Use XeSS SR ou uma compilação com DLSS NGX.' 'Use XeSS SR or a build with DLSS NGX.') }
                if ($now.dlss -eq 'off') { return (T 'Precisa de reconstrução de imagem ligada.' 'Needs super resolution on.') }
                return ''
            }
            if ($now.sr -eq 'xess') { return (T 'FG NVIDIA exige DLSS.' 'NVIDIA FG needs DLSS.') }
            if ($now.dlss -eq 'off') { return (T 'Precisa do DLSS ligado.' 'Needs DLSS on.') }
            $fgCard = Get-FgCard $card
            if ($fgCard.most -lt 2) {
                if ($fgCard.arch -in 'ampere', 'turing') {
                    if ((Get-MfgUnlock) -eq '0') { return (T 'Em RTX 30/20 exige o desbloqueio; VICTORY_MFG_UNLOCK=0 o desliga.' 'On RTX 30/20 it needs the unlock; VICTORY_MFG_UNLOCK=0 turns it off.') }
                    return (T 'Falta o MFG Unlocker: Ajuda, Baixar arquivos da NVIDIA.' 'MFG Unlocker is missing: Help, Download NVIDIA files.')
                }
                return (T 'Precisa de uma RTX com geração de quadros.' 'Needs an RTX card with frame generation.')
            }
            if (-not $hags) { return (T 'Ligue o agendamento de GPU por hardware no Windows.' 'Turn on hardware-accelerated GPU scheduling in Windows.') }
            if ([int]$v -gt $fgCard.most) {
                $held = if ($fgCard.held) { " $($fgCard.held)" } else { '' }
                return (T "Nesta placa o máximo é $($fgCard.most)×.$held" "The highest on this card is $($fgCard.most)×.$held")
            }
        }
        'fgui' {
            if ($now.fg -like 'xess*') { return (T 'Ajuste do DLSS FG.' 'DLSS FG setting.') }
            if ($x) { return (T 'Só no Series S.' 'Series S only.') }
            if ($now.fg -eq '0') { return (T 'Com a geração de quadros ligada.' 'With frame generation on.') }
        }
        'measure' {
            if ($v -and -not (Find-PresentMon)) {
                if ($script:presentMonRefused) { return (T "O PresentMon roda como administrador e não pode ficar onde um usuário comum o troque: $($script:presentMonRefused). Instale em C:\Program Files\PresentMon." "PresentMon runs as administrator and cannot sit where an ordinary user can replace it: $($script:presentMonRefused). Install it in C:\Program Files\PresentMon.") }
                return (T 'Coloque o PresentMon*.exe em C:\Program Files\PresentMon (ou numa pasta que só administradores alteram).' 'Put PresentMon*.exe in C:\Program Files\PresentMon (or a folder only administrators can change).')
            }
        }
        'lsfg' { if ($v -and -not $lossless) { return (T 'Instale o Lossless Scaling pela Steam.' 'Install Lossless Scaling from Steam.') } }
        'xessui' { if ($now.fg -notlike 'xess*') { return (T 'Com XeSS-FG ligado.' 'With XeSS-FG on.') } }
        'xessdefer' { if ($now.fg -notlike 'xess*') { return (T 'Com XeSS-FG ligado.' 'With XeSS-FG on.') } }
        'mip' { if ($now.sr -eq 'xess') { return (T 'Ajuste exclusivo do DLSS.' 'DLSS-only setting.') }; if ($v -and $now.dlss -eq 'off') { return (T 'Com o DLSS ligado.' 'With DLSS on.') } }
        'reflex' {
            if ($now.fg -like 'xess*' -or $now.sr -eq 'xess') { return (T 'Indisponível com XeSS.' 'Unavailable with XeSS.') }
            if ($v -and $now.dlss -eq 'off') { return (T 'Com o DLSS ligado.' 'With DLSS on.') }
            if ($v -and -not (Streamline-Loaded (Vars))) { return (T 'Só no Series X (ou no pacote pronto), onde o DLSS passa pelo Streamline.' 'Series X (or the release package) only, where DLSS goes through Streamline.') }
        }
        'aspect' { if ($now.screen -eq '0' -and $v -eq '0') { return (T 'Só em borderless.' 'Borderless only.') } }
        'sens' { if ($now.mouse -eq '0') { return (T 'Com o mouse ligado.' 'With mouse look on.') } }
    }
    ''
}
# Picks the first value that can be, where the one picked no longer can.
# Skipped while Larp is selected so VIctory-only choices stay untouched in panel.json.
function Settle {
    if ($now.engine -eq 'larp') { return }
    # A saved factor the card cannot do falls to its highest, said once (it is saved as that).
    if ($now.fg -match '^\d$') {
        $card = if ($now.card) { $now.card } else { @($cards | Where-Object { $_ -like 'NVIDIA*' }) + $cards | Select-Object -First 1 }
        $fgCard = Get-FgCard $card
        # A factor above 2 saved before the unlock existed is not a choice of it: 2, said once (it is saved as that).
        if ([int]$now.fg -gt 2 -and (Test-FgUnofficial $fgCard.arch $now.fg) -and -not (Test-MfgChosen $now.fg)) {
            $said = T "Geração de quadros $($now.fg)× salva antes do desbloqueio; ficou em 2×. Escolha de novo para usar (não oficial)." "Frame generation $($now.fg)× was saved before the unlock; 2× is used. Pick it again to use it (unofficial)."
            $now.fg = '2'
            try { Notice $said } catch { Write-Host $said }
        }
        $most = $fgCard.most
        if ($most -ge 2 -and [int]$now.fg -gt $most) {
            $said = T "Geração de quadros $($now.fg)× não é possível nesta placa; ficou em $most×." "Frame generation $($now.fg)× is not possible on this card; $most× is used."
            $now.fg = "$most"
            try { Notice $said } catch { Write-Host $said }
        }
    }
    foreach ($o in $options) {
        if (Why $o.id $now[$o.id]) {
            $ok = @($o.values | Where-Object { -not (Why $o.id $_[0]) })
            if ($ok) { $now[$o.id] = $ok[0][0] }
        }
    }
}
# Streamline is loaded exactly where the choices end with VICTORY_DLSS=1 (DLSS goes through it; 'ngx' is the other
# route and '0' is off). launcher-native/src/launch.rn states the same rule; scripts/reflex-cases.json is checked against both.
function Streamline-Loaded($e) { $e.VICTORY_DLSS -eq '1' }
# The variables of the choices.
function Vars {
    $xe = $now.fg -like 'xess*'
    $xs = $now.sr -eq 'xess' -and $now.dlss -ne 'off'
    $e = [ordered]@{
        VICTORY_CONSOLE = $now.console; VICTORY_FULLSCREEN = $now.screen; VICTORY_KEEP_ASPECT = $now.aspect; VICTORY_FRAME_INTERVAL_MS = $now.cap
        VICTORY_AMBIENT = $now.light; VICTORY_LOD_SCALE = $now.lod; VICTORY_FPS_LINE = $now.fps
        VICTORY_FRAMEGEN = '0'; VICTORY_FRAME_GEN = '0'
        # warn only: the log holds what should not happen (perf-drop and freeze lines name their cause); diagnostics runs add victory_gpu::frames=info (docs/measuring.md)
        VICTORY_LOG = 'warn'
    }
    if ($now.card) { $e.VICTORY_ADAPTER = $now.card }
    if ($now.monitor) { $e.VICTORY_MONITOR = $now.monitor }
    if ($now.vsync -eq '1' -and $now.fg -eq '0') { $e.VICTORY_VSYNC = '1' }
    # Steady frame pacing adds delay: the player's choice. A recorded run (Measure) judges the frames as they are ready.
    if ($now.pacer -eq '1') { $e.VICTORY_FRAME_PACER = '1' }
    if ($now.measure -eq '1') { $e.VICTORY_FRAME_PACER_OFF = '1' }
    if ($now.hdr) { $e.VICTORY_HDR = '1' }
    if ($now.water -eq '1') { $e.VICTORY_WATER_LIGHT = '1'; $e.VICTORY_SHADER_PATCH = '1' }
    # texture quality (claude/quality-free, sampler.rs): auto takes the bias from VICTORY_DLSS_MODE; the anisotropy is a sample count
    if ($now.mip -and -not $xs) { $e.VICTORY_UPSCALE_MIP_BIAS = $now.mip }
    if ($now.aniso) { $e.VICTORY_FORCE_ANISO = $now.aniso }
    if ($now.stats) { $e.VICTORY_PANEL = '1' }
    if ($now.tudo) { $e.VICTORY_TUDO = '1' }
    if ($now.rt -eq '1') { $e.VICTORY_BVH_BUILDER = '1' }
    if ($now.rt -eq 'native') { $e.VICTORY_RT_NATIVE = '1'; $e.VICTORY_BVH_BUILDER = '1' }
    if ($now.model -and -not $xs) { $e.VICTORY_DLSS_PRESET = $now.model }
    $x = $now.console -eq 'series-x'
    if ($x) {
        # Series X: DLSS and frame generation go through Streamline, which the 1440p and wide pictures are made with.
        if ($now.res -ne '4k') { $e.VICTORY_NATIVE_1440P = '1' }
        if ($now.res -like '*x1440') { $e.VICTORY_DISPLAY_WIDE = $now.res }
        if ($now.res -eq 'monitor-native') { $e.VICTORY_DISPLAY_WIDE = 'host' }
        if ($now.dlss -ne 'off' -and -not $xs) {
            $e.VICTORY_DLSS = if ($xe) { 'ngx' } else { '1' }; $e.VICTORY_DLSS_MODE = $now.dlss
            if (-not $xe) {
                if ($sdk) { $e.VICTORY_STREAMLINE_DIR = $sdk }
                # (without frame generation Streamline has to be shown the presents, or it says it saw none)
                if ($now.fg -ne '0') { $e.VICTORY_FRAMEGEN = '1'; $e.VICTORY_FRAMEGEN_X = $now.fg } else { $e.VICTORY_STREAMLINE_PRESENT = '1' }
            }
        }
    } elseif ($prebuilt -and $now.dlss -ne 'off' -and -not $xs) {
        $e.VICTORY_DLSS = '1'; $e.VICTORY_DLSS_MODE = $now.dlss
        if ($sdk) { $e.VICTORY_STREAMLINE_DIR = $sdk }
        # (this path never asks for frame generation, so Streamline is always shown the presents, or it says it saw none)
        $e.VICTORY_STREAMLINE_PRESENT = '1'
    } elseif ($now.dlss -ne 'off' -and -not $xs) {
        $e.VICTORY_DLSS = 'ngx'; $e.VICTORY_DLSS_MODE = $now.dlss
        if (-not $xe -and $now.fg -ne '0') { $e.VICTORY_FRAME_GEN = '1'; $e.VICTORY_FRAME_GEN_FRAMES = "$([int]$now.fg - 1)"; $e.VICTORY_FRAME_GEN_UI = $now.fgui }
    }
    if ($now.dlss -eq 'off') { $e.VICTORY_DLSS = '0' }
    $e.VICTORY_XESS_FG = if ($xe) { '1' } else { '0' }
    $e.VICTORY_XESS_SR = if ($xs) { '1' } else { '0' }
    $e.VICTORY_XESS_ADAPTIVE = if ($now.fg -eq 'xess-adaptive') { '1' } else { '0' }
    $e.VICTORY_XESS_UI = if ($xe -and $now.xessui -eq 'interpolate') { 'interpolate' } else { 'auto' }
    $e.VICTORY_XESS_DEFER_TAG = if ($xe -and $now.xessdefer -eq '1') { '1' } else { '0' }
    if ($xs) { $e.VICTORY_DLSS = '0'; $e.VICTORY_DLSS_MODE = $now.dlss }
    if ($xe -or $xs) {
        # the XeSS swap chain owns presents; explicit zeros also override launch defaults.
        $e.VICTORY_FRAMEGEN = '0'
        $e.VICTORY_FRAME_GEN = '0'
        $e.VICTORY_REFLEX = '0'
        $e.VICTORY_STREAMLINE_PRESENT = '0'
        $e.VICTORY_DLSS_RR = '0'
        # Bounded periodic counters for the first live XeSS qualification.
        $e.VICTORY_LOG = 'warn,victory_gpu::xess=info,victory_gpu::streamline::xess_inputs=info'
        $e.VICTORY_XESS_DIR = Find-Xess
        if (-not $xs -and $now.dlss -ne 'off') {
            $ngxDir = Local 'VICTORY_DLSS_DIR'
            if (-not $ngxDir) {
                $ngxDir = @((Join-Path $root 'third_party\dlss\lib\Windows_x86_64\rel'), (Join-Path $root 'third_party\streamline\bin\x64'), $sdk) | Where-Object { $_ -and (Test-Path -LiteralPath (Join-Path $_ 'nvngx_dlss.dll') -PathType Leaf) } | Select-Object -First 1
            }
            if ($ngxDir) { $e.VICTORY_DLSS_DIR = $ngxDir }
        }
    }
    # Reflex by itself runs through Streamline: asked only where it is loaded, anywhere else it only logs that it stays off.
    if ($now.reflex -and (Streamline-Loaded $e)) { $e.VICTORY_REFLEX = $now.reflex }
    $e
}
if ($Print -and ($now.fg -like 'xess*' -or $now.sr -eq 'xess')) {
    $why = Why 'fg' $now.fg
    if ($why) { throw (T "XeSS-FG: $why" "XeSS-FG: $why") }
}
Settle
if ($Print) {
    # The launcher's own defaults (Play-VIctory.cmd, unconditional lines): a variable the panel sets to something else is shown with them.
    $def = @{}
    foreach ($l in [IO.File]::ReadAllLines("$root\Play-VIctory.cmd")) {
        $m = [regex]::Match($l, '^\s*if not defined (VICTORY_\w+) set "\1=([^"]*)"')
        if ($m.Success) { $def[$m.Groups[1].Value] = $m.Groups[2].Value }
    }
    foreach ($kv in (Vars).GetEnumerator()) {
        $d = $def[$kv.Key]
        "$($kv.Key)=$($kv.Value)" + $(if ($null -ne $d -and $d -ne $kv.Value) { "    # launcher default: $d" })
    }
    return
}

# --- the window
# Motion: off when Windows asks for less animation (and in a -Shot picture); the durations below are then a blink and nothing loops.
$motion = [Windows.SystemParameters]::ClientAreaAnimation -and -not $Shot
$tok = if ($motion) { @{ D = '0:0:0.16'; T = '0:0:0.28'; ENTER = '0:0:0.55'; SWAY = '0:0:5.5'; SWAYB = '0:0:7'; PULSE = '0:0:1.5'; FOREVER = 'Forever' } }
       else { @{ D = '0:0:0.001'; T = '0:0:0.001'; ENTER = '0:0:0.001'; SWAY = '0:0:0.001'; SWAYB = '0:0:0.001'; PULSE = '0:0:0.001'; FOREVER = '1x' } }
$xs = @'
<Window xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation" xmlns:x="http://schemas.microsoft.com/winfx/2006/xaml"
  Title="Butuca's Build" Width="1120" Height="760" MinWidth="960" MinHeight="640" WindowStartupLocation="CenterScreen" Background="#0A0714"
  Foreground="#F6F1FA" FontFamily="Bahnschrift, Segoe UI" FontSize="14" UseLayoutRounding="True" TextOptions.TextFormattingMode="Display"
  WindowStyle="None" ResizeMode="CanResize">
  <WindowChrome.WindowChrome><WindowChrome CaptionHeight="52" ResizeBorderThickness="6" GlassFrameThickness="0" CornerRadius="0"/></WindowChrome.WindowChrome>
  <Window.Triggers>
    <EventTrigger RoutedEvent="FrameworkElement.Loaded">
      <BeginStoryboard><Storyboard>
        <DoubleAnimation Storyboard.TargetName="Root" Storyboard.TargetProperty="Opacity" From="0" To="1" Duration="@ENTER@"/>
        <DoubleAnimation Storyboard.TargetName="HeroShift" Storyboard.TargetProperty="Y" From="-14" To="0" Duration="@ENTER@"><DoubleAnimation.EasingFunction><CubicEase EasingMode="EaseOut"/></DoubleAnimation.EasingFunction></DoubleAnimation>
        <DoubleAnimation Storyboard.TargetName="SwayA" Storyboard.TargetProperty="Angle" From="-1.6" To="1.6" Duration="@SWAY@" AutoReverse="True" RepeatBehavior="@FOREVER@"><DoubleAnimation.EasingFunction><SineEase EasingMode="EaseInOut"/></DoubleAnimation.EasingFunction></DoubleAnimation>
        <DoubleAnimation Storyboard.TargetName="SwayB" Storyboard.TargetProperty="Angle" From="1.4" To="-1.4" Duration="@SWAYB@" AutoReverse="True" RepeatBehavior="@FOREVER@"><DoubleAnimation.EasingFunction><SineEase EasingMode="EaseInOut"/></DoubleAnimation.EasingFunction></DoubleAnimation>
        <DoubleAnimation Storyboard.TargetName="SunGlow" Storyboard.TargetProperty="Opacity" From="0.7" To="1" Duration="@SWAYB@" AutoReverse="True" RepeatBehavior="@FOREVER@"/>
      </Storyboard></BeginStoryboard>
    </EventTrigger>
  </Window.Triggers>
  <Window.Resources>
    <!-- Look: one block. Night violet ground, a dusk gradient (pink to orange) for what is chosen and for PLAY, teal for focus and 'on'.
         Text on the gradient is dark (about 5:1 or better); light text on the dark ground is 7:1 or better. All drawn here, no images. -->
    <LinearGradientBrush x:Key="BrAccent" StartPoint="0,0" EndPoint="1,1"><GradientStop Color="#FF3D8B" Offset="0"/><GradientStop Color="#FF8A3D" Offset="1"/></LinearGradientBrush>
    <LinearGradientBrush x:Key="BrSheen" StartPoint="0,0" EndPoint="0,1"><GradientStop Color="#38FFFFFF" Offset="0"/><GradientStop Color="#00FFFFFF" Offset="0.55"/></LinearGradientBrush>
    <!-- a palm, base at 0,0, crown at about 29,-118 -->
    <Geometry x:Key="PalmGeo">M -3,0 C 2,-40 14,-80 28,-118 L 31,-117 C 20,-78 10,-40 5,0 Z
      M 29,-118 C 48,-140 78,-134 100,-108 C 80,-124 52,-126 29,-118 Z M 29,-118 C 10,-140 -20,-134 -42,-108 C -22,-124 6,-126 29,-118 Z
      M 29,-118 C 40,-146 62,-156 84,-150 C 64,-146 46,-136 29,-118 Z M 29,-118 C 18,-146 -4,-156 -26,-150 C -6,-146 12,-136 29,-118 Z
      M 29,-118 C 24,-140 28,-158 36,-170 C 36,-152 34,-134 29,-118 Z
      M 29,-118 C 50,-122 74,-110 90,-84 C 72,-102 50,-112 29,-118 Z M 29,-118 C 8,-122 -16,-110 -32,-84 C -14,-102 8,-112 29,-118 Z</Geometry>
    <Style x:Key="Seg" TargetType="RadioButton">
      <Setter Property="Foreground" Value="#D4CCE6"/><Setter Property="Cursor" Value="Hand"/><Setter Property="Margin" Value="0,0,8,8"/>
      <Setter Property="ToolTipService.ShowOnDisabled" Value="True"/>
      <Setter Property="Template"><Setter.Value><ControlTemplate TargetType="RadioButton">
        <Grid>
          <Border x:Name="b" Background="#1B1432" BorderBrush="#35295A" BorderThickness="1" CornerRadius="9"/>
          <Border x:Name="hov" BorderBrush="#FF6AA6" BorderThickness="1" CornerRadius="9" Opacity="0"/>
          <Border x:Name="fill" Background="{StaticResource BrAccent}" CornerRadius="9" Opacity="0"/>
          <ContentPresenter Margin="15,9" HorizontalAlignment="Center" VerticalAlignment="Center"/>
        </Grid>
        <ControlTemplate.Triggers>
          <Trigger Property="IsMouseOver" Value="True"><Trigger.EnterActions><BeginStoryboard><Storyboard><DoubleAnimation Storyboard.TargetName="hov" Storyboard.TargetProperty="Opacity" To="1" Duration="@D@"/></Storyboard></BeginStoryboard></Trigger.EnterActions>
            <Trigger.ExitActions><BeginStoryboard><Storyboard><DoubleAnimation Storyboard.TargetName="hov" Storyboard.TargetProperty="Opacity" To="0" Duration="@D@"/></Storyboard></BeginStoryboard></Trigger.ExitActions></Trigger>
          <Trigger Property="IsKeyboardFocused" Value="True"><Setter TargetName="b" Property="BorderBrush" Value="#2DE2C8"/></Trigger>
          <Trigger Property="IsChecked" Value="True"><Setter Property="Foreground" Value="#1A0612"/>
            <Setter TargetName="fill" Property="Effect"><Setter.Value><DropShadowEffect Color="#FF3D8B" BlurRadius="16" ShadowDepth="0" Opacity="0.5"/></Setter.Value></Setter>
            <Trigger.EnterActions><BeginStoryboard><Storyboard><DoubleAnimation Storyboard.TargetName="fill" Storyboard.TargetProperty="Opacity" To="1" Duration="@D@"/></Storyboard></BeginStoryboard></Trigger.EnterActions>
            <Trigger.ExitActions><BeginStoryboard><Storyboard><DoubleAnimation Storyboard.TargetName="fill" Storyboard.TargetProperty="Opacity" To="0" Duration="@D@"/></Storyboard></BeginStoryboard></Trigger.ExitActions></Trigger>
          <Trigger Property="IsEnabled" Value="False"><Setter Property="Opacity" Value="0.38"/></Trigger>
        </ControlTemplate.Triggers></ControlTemplate></Setter.Value></Setter>
    </Style>
    <Style x:Key="Tab" TargetType="RadioButton">
      <Setter Property="Foreground" Value="#A89FC0"/><Setter Property="FontSize" Value="16"/><Setter Property="Cursor" Value="Hand"/><Setter Property="Margin" Value="0,0,26,0"/>
      <Setter Property="Template"><Setter.Value><ControlTemplate TargetType="RadioButton">
        <Grid Background="Transparent">
          <ContentPresenter Margin="0,6,0,10"/>
          <Border x:Name="ul" Height="3" CornerRadius="2" VerticalAlignment="Bottom" Background="{StaticResource BrAccent}" RenderTransformOrigin="0.5,0.5"><Border.RenderTransform><ScaleTransform ScaleX="0"/></Border.RenderTransform></Border>
        </Grid>
        <ControlTemplate.Triggers>
          <Trigger Property="IsMouseOver" Value="True"><Setter Property="Foreground" Value="#F6F1FA"/></Trigger>
          <Trigger Property="IsKeyboardFocused" Value="True"><Setter Property="Foreground" Value="#2DE2C8"/></Trigger>
          <Trigger Property="IsChecked" Value="True"><Setter Property="Foreground" Value="#F6F1FA"/>
            <Trigger.EnterActions><BeginStoryboard><Storyboard><DoubleAnimation Storyboard.TargetName="ul" Storyboard.TargetProperty="(UIElement.RenderTransform).(ScaleTransform.ScaleX)" To="1" Duration="@T@"><DoubleAnimation.EasingFunction><CubicEase EasingMode="EaseOut"/></DoubleAnimation.EasingFunction></DoubleAnimation></Storyboard></BeginStoryboard></Trigger.EnterActions>
            <Trigger.ExitActions><BeginStoryboard><Storyboard><DoubleAnimation Storyboard.TargetName="ul" Storyboard.TargetProperty="(UIElement.RenderTransform).(ScaleTransform.ScaleX)" To="0" Duration="@D@"/></Storyboard></BeginStoryboard></Trigger.ExitActions></Trigger>
        </ControlTemplate.Triggers></ControlTemplate></Setter.Value></Setter>
    </Style>
    <!-- a raised panel that lifts and glows a little under the pointer: the options (OptCard) and the presets (Card) -->
    <Style x:Key="OptCard" TargetType="ContentControl">
      <Setter Property="Margin" Value="0,0,0,12"/><Setter Property="IsTabStop" Value="False"/>
      <Setter Property="Template"><Setter.Value><ControlTemplate TargetType="ContentControl">
        <Grid><Grid.RenderTransform><TranslateTransform/></Grid.RenderTransform>
          <Border Background="#140E26" BorderBrush="#2A2048" BorderThickness="1" CornerRadius="12"/>
          <Border x:Name="hov" BorderBrush="#5B3F9A" BorderThickness="1" CornerRadius="12" Opacity="0"/>
          <ContentPresenter Margin="18,14,18,8"/>
        </Grid>
        <ControlTemplate.Triggers>
          <Trigger Property="IsMouseOver" Value="True"><Trigger.EnterActions><BeginStoryboard><Storyboard><DoubleAnimation Storyboard.TargetName="hov" Storyboard.TargetProperty="Opacity" To="1" Duration="@D@"/></Storyboard></BeginStoryboard></Trigger.EnterActions>
            <Trigger.ExitActions><BeginStoryboard><Storyboard><DoubleAnimation Storyboard.TargetName="hov" Storyboard.TargetProperty="Opacity" To="0" Duration="@D@"/></Storyboard></BeginStoryboard></Trigger.ExitActions></Trigger>
        </ControlTemplate.Triggers></ControlTemplate></Setter.Value></Setter>
    </Style>
    <Style x:Key="Card" TargetType="Button">
      <Setter Property="Foreground" Value="#F6F1FA"/><Setter Property="Cursor" Value="Hand"/><Setter Property="HorizontalContentAlignment" Value="Left"/><Setter Property="Margin" Value="0,0,0,7"/>
      <Setter Property="BorderBrush" Value="#2E2250"/>
      <Setter Property="Template"><Setter.Value><ControlTemplate TargetType="Button">
        <Grid RenderTransformOrigin="0.5,0.5"><Grid.RenderTransform><TranslateTransform x:Name="lift"/></Grid.RenderTransform>
          <Border x:Name="b" Background="#171030" BorderBrush="{TemplateBinding BorderBrush}" BorderThickness="1" CornerRadius="10"/>
          <Border x:Name="hov" Background="#1FFF3D8B" CornerRadius="10" Opacity="0"/>
          <ContentPresenter Margin="14,10" HorizontalAlignment="Stretch"/>
        </Grid>
        <ControlTemplate.Triggers>
          <Trigger Property="IsMouseOver" Value="True"><Trigger.EnterActions><BeginStoryboard><Storyboard>
              <DoubleAnimation Storyboard.TargetName="hov" Storyboard.TargetProperty="Opacity" To="1" Duration="@D@"/>
              <DoubleAnimation Storyboard.TargetName="lift" Storyboard.TargetProperty="Y" To="-2" Duration="@D@"/></Storyboard></BeginStoryboard></Trigger.EnterActions>
            <Trigger.ExitActions><BeginStoryboard><Storyboard>
              <DoubleAnimation Storyboard.TargetName="hov" Storyboard.TargetProperty="Opacity" To="0" Duration="@D@"/>
              <DoubleAnimation Storyboard.TargetName="lift" Storyboard.TargetProperty="Y" To="0" Duration="@D@"/></Storyboard></BeginStoryboard></Trigger.ExitActions></Trigger>
          <Trigger Property="IsKeyboardFocused" Value="True"><Setter TargetName="b" Property="BorderBrush" Value="#2DE2C8"/></Trigger>
        </ControlTemplate.Triggers></ControlTemplate></Setter.Value></Setter>
    </Style>
    <Style x:Key="Play" TargetType="Button">
      <Setter Property="Foreground" Value="#1A0612"/><Setter Property="FontSize" Value="28"/><Setter Property="FontWeight" Value="Bold"/><Setter Property="Cursor" Value="Hand"/>
      <Setter Property="Template"><Setter.Value><ControlTemplate TargetType="Button">
        <Grid RenderTransformOrigin="0.5,0.5"><Grid.RenderTransform><ScaleTransform x:Name="sc"/></Grid.RenderTransform>
          <Border x:Name="glow" Margin="12,16,12,-6" CornerRadius="16" Background="{StaticResource BrAccent}" Opacity="0"><Border.Effect><BlurEffect Radius="26"/></Border.Effect></Border>
          <Border x:Name="b" Background="{StaticResource BrAccent}" CornerRadius="14" BorderBrush="#55FFFFFF" BorderThickness="1"/>
          <Border x:Name="shine" Background="{StaticResource BrSheen}" CornerRadius="14"/>
          <ContentPresenter HorizontalAlignment="Center" VerticalAlignment="Center"/>
        </Grid>
        <ControlTemplate.Triggers>
          <Trigger Property="IsEnabled" Value="True"><Trigger.EnterActions><BeginStoryboard x:Name="pulse"><Storyboard>
              <DoubleAnimation Storyboard.TargetName="glow" Storyboard.TargetProperty="Opacity" From="0.22" To="0.7" Duration="@PULSE@" AutoReverse="True" RepeatBehavior="@FOREVER@"><DoubleAnimation.EasingFunction><SineEase EasingMode="EaseInOut"/></DoubleAnimation.EasingFunction></DoubleAnimation></Storyboard></BeginStoryboard></Trigger.EnterActions>
            <Trigger.ExitActions><StopStoryboard BeginStoryboardName="pulse"/></Trigger.ExitActions></Trigger>
          <Trigger Property="IsMouseOver" Value="True"><Trigger.EnterActions><BeginStoryboard><Storyboard>
              <DoubleAnimation Storyboard.TargetName="sc" Storyboard.TargetProperty="ScaleX" To="1.03" Duration="@D@"/><DoubleAnimation Storyboard.TargetName="sc" Storyboard.TargetProperty="ScaleY" To="1.03" Duration="@D@"/></Storyboard></BeginStoryboard></Trigger.EnterActions>
            <Trigger.ExitActions><BeginStoryboard><Storyboard>
              <DoubleAnimation Storyboard.TargetName="sc" Storyboard.TargetProperty="ScaleX" To="1" Duration="@D@"/><DoubleAnimation Storyboard.TargetName="sc" Storyboard.TargetProperty="ScaleY" To="1" Duration="@D@"/></Storyboard></BeginStoryboard></Trigger.ExitActions></Trigger>
          <Trigger Property="IsPressed" Value="True"><Setter TargetName="b" Property="Opacity" Value="0.88"/></Trigger>
          <Trigger Property="IsKeyboardFocused" Value="True"><Setter TargetName="b" Property="BorderBrush" Value="#2DE2C8"/><Setter TargetName="b" Property="BorderThickness" Value="2"/></Trigger>
          <Trigger Property="IsEnabled" Value="False"><Setter TargetName="b" Property="Background" Value="#2A2145"/><Setter TargetName="b" Property="BorderBrush" Value="#3A2E5E"/><Setter TargetName="shine" Property="Visibility" Value="Collapsed"/><Setter Property="Foreground" Value="#A89FC0"/></Trigger>
        </ControlTemplate.Triggers></ControlTemplate></Setter.Value></Setter>
    </Style>
    <Style x:Key="Chrome" TargetType="Button">
      <Setter Property="Foreground" Value="#A89FC0"/><Setter Property="Width" Value="46"/><Setter Property="FontFamily" Value="Segoe MDL2 Assets"/><Setter Property="FontSize" Value="10"/>
      <Setter Property="WindowChrome.IsHitTestVisibleInChrome" Value="True"/>
      <Setter Property="Template"><Setter.Value><ControlTemplate TargetType="Button">
        <Border x:Name="b" Background="Transparent"><ContentPresenter HorizontalAlignment="Center" VerticalAlignment="Center"/></Border>
        <ControlTemplate.Triggers><Trigger Property="IsMouseOver" Value="True"><Setter TargetName="b" Property="Background" Value="#2A2048"/><Setter Property="Foreground" Value="#F6F1FA"/></Trigger></ControlTemplate.Triggers></ControlTemplate></Setter.Value></Setter>
    </Style>
    <Style x:Key="Act" TargetType="Button">
      <Setter Property="BorderBrush" Value="#4A3A78"/>
      <Setter Property="Foreground" Value="#F6F1FA"/><Setter Property="Cursor" Value="Hand"/><Setter Property="Margin" Value="0,0,8,8"/>
      <Setter Property="Template"><Setter.Value><ControlTemplate TargetType="Button">
        <Grid>
          <Border x:Name="b" Background="#1B1432" BorderBrush="{TemplateBinding BorderBrush}" BorderThickness="1" CornerRadius="9"/>
          <Border x:Name="hov" BorderBrush="#FF6AA6" BorderThickness="1" CornerRadius="9" Opacity="0"/>
          <ContentPresenter Margin="15,8" HorizontalAlignment="Center" VerticalAlignment="Center"/>
        </Grid>
        <ControlTemplate.Triggers>
          <Trigger Property="IsMouseOver" Value="True"><Trigger.EnterActions><BeginStoryboard><Storyboard><DoubleAnimation Storyboard.TargetName="hov" Storyboard.TargetProperty="Opacity" To="1" Duration="@D@"/></Storyboard></BeginStoryboard></Trigger.EnterActions>
            <Trigger.ExitActions><BeginStoryboard><Storyboard><DoubleAnimation Storyboard.TargetName="hov" Storyboard.TargetProperty="Opacity" To="0" Duration="@D@"/></Storyboard></BeginStoryboard></Trigger.ExitActions></Trigger>
          <Trigger Property="IsKeyboardFocused" Value="True"><Setter TargetName="b" Property="BorderBrush" Value="#2DE2C8"/></Trigger>
          <Trigger Property="IsEnabled" Value="False"><Setter Property="Opacity" Value="0.38"/></Trigger>
        </ControlTemplate.Triggers></ControlTemplate></Setter.Value></Setter>
    </Style>
    <Style TargetType="ToolTip"><Setter Property="Background" Value="#1B1233"/><Setter Property="Foreground" Value="#F6F1FA"/><Setter Property="BorderBrush" Value="#FF3D8B"/><Setter Property="Padding" Value="10,6"/></Style>
    <Style TargetType="ScrollBar"><Setter Property="Width" Value="6"/><Setter Property="Background" Value="Transparent"/>
      <Setter Property="Template"><Setter.Value><ControlTemplate TargetType="ScrollBar"><Track x:Name="PART_Track" IsDirectionReversed="True"><Track.Thumb><Thumb><Thumb.Template><ControlTemplate TargetType="Thumb"><Border Background="#43336F" CornerRadius="3"/></ControlTemplate></Thumb.Template></Thumb></Track.Thumb></Track></ControlTemplate></Setter.Value></Setter></Style>
  </Window.Resources>
  <Border BorderBrush="#2A2048" BorderThickness="1" Background="#0A0714">
  <Grid x:Name="Root">
    <Grid.LayoutTransform><ScaleTransform x:Name="Zoom"/></Grid.LayoutTransform>
    <Grid.ColumnDefinitions><ColumnDefinition Width="330"/><ColumnDefinition Width="*"/></Grid.ColumnDefinitions>
    <Border Grid.Column="0" BorderBrush="#221A3C" BorderThickness="0,0,1,0" Background="#0C0818">
      <DockPanel LastChildFill="True">
        <Grid DockPanel.Dock="Top" Height="196" ClipToBounds="True">
          <Canvas Width="330" Height="196" HorizontalAlignment="Left" VerticalAlignment="Top">
            <Canvas.RenderTransform><TranslateTransform x:Name="HeroShift"/></Canvas.RenderTransform>
            <Rectangle Width="330" Height="140" Canvas.Top="0"><Rectangle.Fill><LinearGradientBrush StartPoint="0,0" EndPoint="0,1"><GradientStop Color="#160835" Offset="0"/><GradientStop Color="#4B1670" Offset="0.42"/><GradientStop Color="#D8386F" Offset="0.82"/><GradientStop Color="#FF9150" Offset="1"/></LinearGradientBrush></Rectangle.Fill></Rectangle>
            <Ellipse x:Name="SunGlow" Width="250" Height="250" Canvas.Left="75" Canvas.Top="-7"><Ellipse.Fill><RadialGradientBrush><GradientStop Color="#99FF6A8A" Offset="0"/><GradientStop Color="#00FF6A8A" Offset="1"/></RadialGradientBrush></Ellipse.Fill></Ellipse>
            <Ellipse Width="92" Height="92" Canvas.Left="150" Canvas.Top="70"><Ellipse.Fill><LinearGradientBrush StartPoint="0,0" EndPoint="0,1"><GradientStop Color="#FFE9A8" Offset="0"/><GradientStop Color="#FFA24D" Offset="0.55"/><GradientStop Color="#FF4F8B" Offset="1"/></LinearGradientBrush></Ellipse.Fill></Ellipse>
            <Path Fill="#2A0E4A" Opacity="0.9" Data="M92,135 V83 H101 V135 Z M96,83 V74 H97 V83 Z M101,135 V87 H122 V135 Z M111,87 V78 H112 V87 Z M124,135 V106 H138 V135 Z M138,135 V96 H150 V135 Z M150,135 V101 H161 V135 Z M163,135 V95 H172 V135 Z M167,95 V86 H168 V95 Z M172,135 V119 H193 V135 Z M193,135 V100 H211 V135 Z M202,100 V91 H203 V100 Z M213,135 V77 H230 V135 Z M232,135 V72 H251 V135 Z M253,135 V87 H271 V135 Z M271,135 V94 H293 V135 Z M293,135 V106 H313 V135 Z M313,135 V87 H322 V135 Z M324,135 V109 H341 V135 Z M332,109 V100 H333 V109 Z"/>
            <Path Fill="#FF9AD0" Opacity="0.85" Data="M94,87 h2 v2 h-2 Z M94,129 h2 v2 h-2 Z M107,103 h2 v2 h-2 Z M119,109 h2 v2 h-2 Z M119,115 h2 v2 h-2 Z M107,121 h2 v2 h-2 Z M111,127 h2 v2 h-2 Z M140,112 h2 v2 h-2 Z M140,118 h2 v2 h-2 Z M140,124 h2 v2 h-2 Z M144,124 h2 v2 h-2 Z M152,105 h2 v2 h-2 Z M152,129 h2 v2 h-2 Z M165,123 h2 v2 h-2 Z M165,129 h2 v2 h-2 Z M174,123 h2 v2 h-2 Z M178,129 h2 v2 h-2 Z M186,129 h2 v2 h-2 Z M195,104 h2 v2 h-2 Z M203,104 h2 v2 h-2 Z M199,110 h2 v2 h-2 Z M223,81 h2 v2 h-2 Z M219,93 h2 v2 h-2 Z M227,93 h2 v2 h-2 Z M219,105 h2 v2 h-2 Z M227,105 h2 v2 h-2 Z M227,117 h2 v2 h-2 Z M223,123 h2 v2 h-2 Z M246,76 h2 v2 h-2 Z M234,88 h2 v2 h-2 Z M238,88 h2 v2 h-2 Z M242,88 h2 v2 h-2 Z M246,88 h2 v2 h-2 Z M234,94 h2 v2 h-2 Z M238,94 h2 v2 h-2 Z M234,100 h2 v2 h-2 Z M238,100 h2 v2 h-2 Z M242,100 h2 v2 h-2 Z M234,118 h2 v2 h-2 Z M234,124 h2 v2 h-2 Z M246,124 h2 v2 h-2 Z M234,130 h2 v2 h-2 Z M242,130 h2 v2 h-2 Z M246,130 h2 v2 h-2 Z M259,91 h2 v2 h-2 Z M255,97 h2 v2 h-2 Z M259,97 h2 v2 h-2 Z M267,97 h2 v2 h-2 Z M285,98 h2 v2 h-2 Z M273,110 h2 v2 h-2 Z M285,110 h2 v2 h-2 Z M281,128 h2 v2 h-2 Z M299,110 h2 v2 h-2 Z M295,116 h2 v2 h-2 Z M299,116 h2 v2 h-2 Z M307,116 h2 v2 h-2 Z M303,122 h2 v2 h-2 Z M307,122 h2 v2 h-2 Z M303,128 h2 v2 h-2 Z M307,128 h2 v2 h-2 Z M319,91 h2 v2 h-2 Z M319,121 h2 v2 h-2 Z M315,127 h2 v2 h-2 Z M330,119 h2 v2 h-2 Z M338,125 h2 v2 h-2 Z"/>
            <Rectangle Width="330" Height="64" Canvas.Top="135"><Rectangle.Fill><LinearGradientBrush StartPoint="0,0" EndPoint="0,1"><GradientStop Color="#0F6A7C" Offset="0"/><GradientStop Color="#0C2447" Offset="0.55"/><GradientStop Color="#0C0818" Offset="1"/></LinearGradientBrush></Rectangle.Fill></Rectangle>
            <Rectangle Width="330" Height="1" Canvas.Top="135" Fill="#80FFB4C8"/>
            <Rectangle Width="78" Height="2" Canvas.Left="157" Canvas.Top="139" Fill="#B0FF9A4D"/><Rectangle Width="58" Height="2" Canvas.Left="167" Canvas.Top="145" Fill="#90FF7A5A"/>
            <Rectangle Width="40" Height="2" Canvas.Left="176" Canvas.Top="151" Fill="#70FF5C8A"/><Rectangle Width="24" Height="2" Canvas.Left="184" Canvas.Top="157" Fill="#50FF5C8A"/>
            <Rectangle Width="60" Height="2" Canvas.Left="40" Canvas.Top="147" Fill="#402DE2C8"/><Rectangle Width="36" Height="2" Canvas.Left="60" Canvas.Top="154" Fill="#302DE2C8"/>
            <Path Fill="#0D0620" Canvas.Left="0" Canvas.Top="0"><Path.RenderTransform><TransformGroup><RotateTransform x:Name="SwayA" CenterX="0" CenterY="0"/><ScaleTransform ScaleX="-1.05" ScaleY="1.05"/><TranslateTransform X="306" Y="206"/></TransformGroup></Path.RenderTransform><Path.Data><StaticResource ResourceKey="PalmGeo"/></Path.Data></Path>
            <Path Fill="#0D0620" Canvas.Left="0" Canvas.Top="0"><Path.RenderTransform><TransformGroup><RotateTransform x:Name="SwayB" CenterX="0" CenterY="0"/><ScaleTransform ScaleX="0.72" ScaleY="0.72"/><TranslateTransform X="-6" Y="204"/></TransformGroup></Path.RenderTransform><Path.Data><StaticResource ResourceKey="PalmGeo"/></Path.Data></Path>
            <TextBlock Canvas.Left="44" Canvas.Top="152" FontSize="30" FontWeight="Bold" FontFamily="Bahnschrift SemiBold Condensed, Bahnschrift, Segoe UI"><Run Text="BUTUCA'S "/><Run Text="BUILD" Foreground="#FF7AA8"/></TextBlock>
          </Canvas>
        </Grid>
        <StackPanel DockPanel.Dock="Bottom" Margin="22,0,22,22">
          <TextBlock x:Name="Summary" TextWrapping="Wrap" FontSize="15" Margin="0,0,0,6"/>
          <TextBlock x:Name="Diff" TextWrapping="Wrap" Foreground="#A89FC0" FontSize="12.5" Margin="0,0,0,6"/>
          <TextBlock x:Name="Warn" TextWrapping="Wrap" Foreground="#FFB067" FontSize="13" Margin="0,0,0,12"/>
          <Button x:Name="Upd" Style="{StaticResource Card}" BorderBrush="#FF3D8B" Visibility="Collapsed" Margin="0,0,0,10"/>
          <Button x:Name="UpdLarp" Style="{StaticResource Card}" BorderBrush="#2DE2C8" Visibility="Collapsed" Margin="0,0,0,10"/>
          <Button x:Name="Fix" Style="{StaticResource Card}" BorderBrush="#FFB067" Visibility="Collapsed" Margin="0,0,0,10"/>
          <Button x:Name="Go" Style="{StaticResource Play}" Height="62" IsDefault="True"/>
          <TextBlock x:Name="Status" TextWrapping="Wrap" Foreground="#A89FC0" FontSize="12" Margin="0,12,0,0"/>
          <TextBlock x:Name="Keys" TextWrapping="Wrap" Foreground="#8F86AB" FontSize="11" Margin="0,6,0,0"/>
        </StackPanel>
        <ScrollViewer VerticalScrollBarVisibility="Auto" HorizontalScrollBarVisibility="Disabled" Margin="22,10,14,8">
          <StackPanel Margin="0,0,8,0">
            <TextBlock x:Name="PresetsTitle" Foreground="#A89FC0" Margin="0,0,0,8" FontSize="13"/>
            <StackPanel x:Name="Presets"/>
          </StackPanel>
        </ScrollViewer>
      </DockPanel>
    </Border>
    <Grid Grid.Column="1">
      <Grid.Background><RadialGradientBrush Center="1,0" GradientOrigin="1,0" RadiusX="0.9" RadiusY="0.55"><GradientStop Color="#26FF3D8B" Offset="0"/><GradientStop Color="#00FF3D8B" Offset="1"/></RadialGradientBrush></Grid.Background>
      <Grid.RowDefinitions><RowDefinition Height="52"/><RowDefinition Height="Auto"/><RowDefinition Height="Auto"/><RowDefinition Height="*"/></Grid.RowDefinitions>
      <StackPanel x:Name="Strip" Orientation="Horizontal" VerticalAlignment="Center" Margin="34,0,100,0"/>
      <StackPanel Orientation="Horizontal" HorizontalAlignment="Right"><Button x:Name="Min" Style="{StaticResource Chrome}" Content="&#xE921;"/><Button x:Name="Close" Style="{StaticResource Chrome}" Content="&#xE8BB;" IsCancel="True"/></StackPanel>
      <StackPanel x:Name="Tabs" Grid.Row="1" Orientation="Horizontal" Margin="34,0,34,10"/>
      <Border Grid.Row="1" Height="1" Background="#2A2048" VerticalAlignment="Bottom" Margin="34,0,34,10"/>
      <TextBlock x:Name="Intro" Grid.Row="2" TextWrapping="Wrap" Foreground="#FFB067" FontSize="13" Margin="34,0,34,10" Visibility="Collapsed"/>
      <ScrollViewer x:Name="Scroll" Grid.Row="3" VerticalScrollBarVisibility="Auto"><StackPanel x:Name="Body" Margin="34,6,28,24"><StackPanel.RenderTransform><TranslateTransform x:Name="BodyShift"/></StackPanel.RenderTransform></StackPanel></ScrollViewer>
    </Grid>
  </Grid></Border>
</Window>
'@
foreach ($k in $tok.Keys) { $xs = $xs.Replace("@$k@", $tok[$k]) }
[xml]$xaml = $xs
$win = [Windows.Markup.XamlReader]::Load((New-Object Xml.XmlNodeReader $xaml))
$ui = @{}
foreach ($n in 'PresetsTitle', 'Presets', 'Summary', 'Diff', 'Warn', 'Upd', 'UpdLarp', 'Fix', 'Go', 'Status', 'Keys', 'Intro', 'Zoom', 'Min', 'Close', 'Tabs', 'Body', 'Scroll', 'BodyShift', 'Strip') { $ui[$n] = $win.FindName($n) }
# Size: the 1120×760 base is drawn at a zoom. Ctrl + and Ctrl − change it, Ctrl 0 brings the screen's own back; it is kept with the choices.
# A screen of 1440p or more at 100 % starts at 1.25 or 1.5: the window is a fixed size of device-independent pixels, so a 4K screen at 200 % needs nothing.
$wa = [Windows.SystemParameters]::WorkArea
$autoZoom = if ($wa.Height -ge 1600) { 1.5 } elseif ($wa.Height -ge 1250) { 1.25 } else { 1.0 }
function Fit {
    if ($Shot) { $ui.Zoom.ScaleX = 1; $ui.Zoom.ScaleY = 1; $win.Width = 1120; $win.Height = 760; return }   # a picture of the window is always the base size
    $z = [math]::Min($(if ($now._zoom) { $now._zoom } else { $autoZoom }), [math]::Min(($wa.Width - 24) / 960, ($wa.Height - 24) / 640))
    $ui.Zoom.ScaleX = $z; $ui.Zoom.ScaleY = $z
    $win.MinWidth = 960 * $z; $win.MinHeight = 640 * $z
    $win.Width = [math]::Min(1120 * $z, $wa.Width - 24); $win.Height = [math]::Min(760 * $z, $wa.Height - 24)
}
Fit
$brush = New-Object Windows.Media.BrushConverter
function Brush([string]$c) { $brush.ConvertFromString($c) }
$ui.PresetsTitle.Text = T 'Predefinições' 'Presets'
$script:tab = 0
$script:busy = $false
$rows = @{}

function Text([string]$s, [double]$size, [string]$colour) {
    $t = New-Object Windows.Controls.TextBlock
    $t.Text = $s; $t.FontSize = $size; $t.Foreground = Brush $colour; $t.TextWrapping = 'Wrap'
    $t
}
# A raised panel (OptCard style) around $inner: one option, one folder.
function New-Card($inner) {
    $c = New-Object Windows.Controls.ContentControl
    $c.Style = $win.Resources['OptCard']; $c.Content = $inner
    $c
}
# Tab change: the page fades in and slides up a little (not with reduced motion).
function Page-In {
    if (-not $motion) { return }
    $e = New-Object Windows.Media.Animation.CubicEase; $e.EasingMode = 'EaseOut'
    $fade = New-Object Windows.Media.Animation.DoubleAnimation(0, 1, [TimeSpan]::FromMilliseconds(220))
    $rise = New-Object Windows.Media.Animation.DoubleAnimation(14, 0, [TimeSpan]::FromMilliseconds(300)); $rise.EasingFunction = $e
    $ui.Body.BeginAnimation([Windows.UIElement]::OpacityProperty, $fade)
    $ui.BodyShift.BeginAnimation([Windows.Media.TranslateTransform]::YProperty, $rise)
}
function Update {
    if (-not $rows.Count) { return }
    Settle
    $isLarp = $now.engine -eq 'larp'
    $script:busy = $true
    $changed = 0
    foreach ($o in $options) {
        $r = $rows[$o.id]
        $showRow = if ($isLarp -and $o.tab -eq 0 -and $o.id -notin 'engine', 'console') { $false } else { $o.tab -eq $script:tab }
        $r.box.Visibility = if ($showRow) { 'Visible' } else { 'Collapsed' }
        $def = Def $o
        foreach ($b in $r.buttons) {
            $why = if ($isLarp -and $o.id -in 'engine', 'console') { '' } else { Why $o.id $b.Tag[1] }
            if ($o.id -eq 'fg') {
                $label = @($o.values | Where-Object { $_[0] -eq $b.Tag[1] })[0][1]
                $card = if ($now.card) { $now.card } else { @($cards | Where-Object { $_ -like 'NVIDIA*' }) + $cards | Select-Object -First 1 }
                if (Test-FgUnofficial (Get-FgCard $card).arch $b.Tag[1]) { $label += T ' (não oficial)' ' (unofficial)' }
                $b.Content.Children[0].Text = $label
            }
            $b.IsEnabled = -not $why
            $b.ToolTip = if ($why) { $why } else { $null }
            $b.IsChecked = $now[$o.id] -eq $b.Tag[1]
        }
        $v = @($o.values | Where-Object { $_[0] -eq $now[$o.id] })[0]
        $note = "$($v[2])"
        if ($o.id -eq 'reflex' -and ($now.fg -like 'xess*' -or $now.sr -eq 'xess')) { $note = T 'Indisponível com XeSS; o ajuste fica salvo para o DLSS.' 'Unavailable with XeSS; the setting stays saved for DLSS.' }
        $r.note.Text = $note.TrimStart('!', '$')
        if ($o.id -eq 'fg') {
            $card = if ($now.card) { $now.card } else { @($cards | Where-Object { $_ -like 'NVIDIA*' }) + $cards | Select-Object -First 1 }
            $held = (Get-FgCard $card).held
            if ($held -like 'external MFG Unlocker not loaded*') { $r.note.Text += T " Sem geração de quadros DLSS nesta placa: $held" " No DLSS frame generation on this card: $held" }
            elseif ($held) { $r.note.Text += T " Travado em 2× nesta placa: $held" " Held at 2× on this card: $held" }
        }
        $r.note.Foreground = Brush $(if ($note.StartsWith('!')) { '#FFB067' } elseif ($note.StartsWith('$')) { '#FF9DB4' } else { '#A89FC0' })
        $r.note.Visibility = if ($note) { 'Visible' } else { 'Collapsed' }
        # a choice off the default says so, beside the label, with what the default is
        if ($now[$o.id] -ne $def) {
            $changed++
            $dv = @($o.values | Where-Object { $_[0] -eq $def })[0]
            $r.chg.Text = (T 'alterado · padrão: ' 'changed · default: ') + $dv[1]
        } else { $r.chg.Text = '' }
    }
    $script:busy = $false
    if ($larpBox) {
        $larpBox.Visibility = if ($isLarp -and $script:tab -eq 0) { 'Visible' } else { 'Collapsed' }
    }
    if ($folderBox) {
        $folderBox.Visibility = if ($script:tab -eq 5) { 'Visible' } else { 'Collapsed' }
        $resetRow.Visibility = if ($script:tab -eq 5) { 'Collapsed' } else { 'Visible' }
        $resetBtn.IsEnabled = $changed -gt 0 -or $script:larpVersion -ne 'latest'
        if ($script:tab -eq 5) { Refresh-Folders }
    }
    if ($keyBox) {
        $keyBox.Visibility = if ($script:tab -eq 2) { 'Visible' } else { 'Collapsed' }
        if ($script:tab -ne 2) { $script:capturing = $null }
        Refresh-Keys
    }
    $i = 0
    foreach ($t in $ui.Tabs.Children) {
        $n = @($options | Where-Object { $_.tab -eq $i -and $now[$_.id] -ne (Def $_) }).Count
        $t.Content = $tabNames[$i] + $(if ($n) { " · $n" } else { '' })
        $i++
    }
    foreach ($b in $ui.Presets.Children) {
        $b.IsEnabled = -not $isLarp
        $b.Opacity = if ($isLarp) { 0.45 } else { 1.0 }
        $on = -not $isLarp
        if ($on) {
            foreach ($k in $b.Tag.Keys) { if ($now[$k] -ne $b.Tag[$k]) { $on = $false } }
        }
        $b.BorderBrush = Brush $(if ($on) { '#2DE2C8' } else { '#2E2250' })
    }
    $name = { param($id) $o = @($options | Where-Object { $_.id -eq $id })[0]; @($o.values | Where-Object { $_[0] -eq $now[$id] })[0][1] }
    if ($isLarp) {
        $verLabel = if ($script:larpVersion -eq 'latest') {
            if ($script:larpLatest) { (T 'mais recente' 'latest') + " ($($script:larpLatest))" } else { T 'mais recente' 'latest' }
        } else { $script:larpVersion }
        $ui.Summary.Text = "Larp · $verLabel" + [Environment]::NewLine + "$(& $name 'console') · options.ini"
        $ui.Diff.Text = T 'As opções do VIctory ficam salvas sem uso enquanto o Larp está escolhido.' 'VIctory options stay saved unused while Larp is picked.'
    } else {
        $dlss = if ($now.dlss -eq 'off') { 'FSR' } elseif ($now.sr -eq 'xess') { 'XeSS ' + (& $name 'dlss') } else { 'DLSS ' + (& $name 'dlss') }
        $fg = if ($now.fg -eq '0') { '' } elseif ($now.fg -eq 'xess-adaptive') { ' · XeSS FG Auto' } elseif ($now.fg -eq 'xess') { ' · XeSS FG 2×' } else { ' · DLSS FG ' + $now.fg + '×' }
        $ui.Summary.Text = "$(& $name 'console') · $(& $name 'res')" + [Environment]::NewLine + "$dlss$fg · $(& $name 'cap') FPS · $(& $name 'screen')"
        $ui.Diff.Text = if ($changed) { (T "$changed escolha(s) fora do padrão. A predefinição Padrão volta tudo." "$changed choice(s) off the default. The Default preset brings them back.") } else { T 'Tudo no padrão do launcher (●).' 'Everything at the launcher default (●).' }
    }
    if ($isLarp -and $script:tab -in 1, 2, 3, 4) {
        $ui.Intro.Text = T 'Motor Larp ativo: estas opções são só do VIctory e ficam salvas sem alteração. O Larp usa o options.ini da pasta dele.' 'Larp engine active: these options are VIctory-only and stay saved untouched. Larp uses its own options.ini.'
        $ui.Intro.Foreground = Brush '#A89FC0'
        $ui.Intro.Visibility = 'Visible'
    } else {
        $ui.Intro.Text = $tabIntro[$script:tab]
        $ui.Intro.Foreground = Brush $(if ($script:tab -eq 2) { '#A89FC0' } else { '#FFB067' })
        $ui.Intro.Visibility = if ($tabIntro[$script:tab]) { 'Visible' } else { 'Collapsed' }
    }
    $w = @()
    if ($isLarp) {
        if ($script:larpOffline -and -not $script:larpInstalled.Count) { $w += (T 'Sem conexão com o GitHub e nenhuma versão do Larp instalada.' 'No GitHub connection and no Larp version installed.') }
    } else {
        if ($now.console -eq 'series-x') { $w += (T 'O Series X é experimental nesta linha.' 'Series X is experimental on this line.') }
        if ($now.rt -ne '0') { $w += (T 'Ray tracing ainda não funciona direito.' 'Ray tracing does not work properly yet.') }
        if ($now.tudo) { $w += (T 'O conjunto não rodado está ligado: um defeito pode vir de qualquer item dele.' 'The not-yet-run set is on: a fault may come from any item in it.') }
        if ($now.fg -notlike 'xess*' -and $now.sr -ne 'xess' -and ($now.console -eq 'series-x' -or $prebuilt) -and $now.dlss -ne 'off' -and -not $sdk) { $w += (T 'Os arquivos da NVIDIA (70 MB) serão baixados antes.' 'NVIDIA''s files (70 MB) will be fetched first.') }
    }
    $ui.Warn.Text = $w -join ' '
    $ui.Warn.Visibility = if ($w) { 'Visible' } else { 'Collapsed' }
}
function Pick($id, $v) { if ($id -eq 'fg') { Set-MfgChosen $v }; $now[$id] = $v; if ($controlVars.ContainsKey($id)) { Write-Controls }; Update; if ($id -eq 'engine') { State } }
function Save {
    if ($Shot) { return }
    $out = [ordered]@{}
    foreach ($k in $now.Keys) { $out[$k] = $now[$k] }
    if ($now.engine -eq 'larp' -or $script:larpVersion -ne 'latest') { $out._larpVersion = $script:larpVersion }
    $out | ConvertTo-Json | Set-Content $file -Encoding UTF8
}

foreach ($p in $presets) {
    $b = New-Object Windows.Controls.Button
    $b.Style = $win.Resources['Card']; $b.Tag = $p.set
    $s = New-Object Windows.Controls.StackPanel
    [void]$s.Children.Add((Text $p.name 16 '#F6F1FA')); [void]$s.Children.Add((Text $p.note.TrimStart('!') 12 $(if ($p.note.StartsWith('!')) { '#FFB067' } else { '#A89FC0' })))
    $b.Content = $s
    $b.Add_Click({ foreach ($k in $this.Tag.Keys) { $now[$k] = $this.Tag[$k] }; Update })
    [void]$ui.Presets.Children.Add($b)
}
$script:tab = $OpenTab
$i = 0
foreach ($t in $tabNames) {
    $b = New-Object Windows.Controls.RadioButton
    $b.Style = $win.Resources['Tab']; $b.Content = $t; $b.Tag = $i; $b.GroupName = 'tabs'; $b.IsChecked = $i -eq $OpenTab
    $b.ToolTip = "Ctrl+$($i + 1)"
    $b.Add_Checked({ $script:tab = $this.Tag; $ui.Scroll.ScrollToTop(); Update; Page-In })
    [void]$ui.Tabs.Children.Add($b); $i++
}
# Restore defaults: every choice back to the launcher's default (the folders are not touched). Shown on the choice tabs.
$resetRow = New-Object Windows.Controls.StackPanel
$resetRow.HorizontalAlignment = 'Right'; $resetRow.Margin = '0,0,0,10'
$resetBtn = New-Object Windows.Controls.Button
$resetBtn.Style = $win.Resources['Act']; $resetBtn.Content = T 'Restaurar padrão' 'Restore defaults'
$resetBtn.ToolTip = T 'Volta todas as escolhas para o padrão do launcher. As pastas não mudam.' 'Puts every choice back to the launcher''s default. The folders do not change.'
$resetBtn.Add_Click({
    $r = [Windows.MessageBox]::Show((T 'Voltar todas as escolhas para o padrão? As pastas não mudam.' 'Put every choice back to the default? The folders do not change.'), "Butuca's Build", 'YesNo', 'Question')
    if ($r -eq 'Yes') { foreach ($o in $options) { $now[$o.id] = Def $o }; $script:larpVersion = 'latest'; Write-Controls; Refresh-LarpVersions; Update; State }
})
[void]$resetRow.Children.Add($resetBtn)
[void]$ui.Body.Children.Add($resetRow)

# --- Larp version card (shown under Motor/Engine when Larp is picked; list cached and refreshed in background).
$script:larpRoot = Get-LarpRoot
$script:larpCacheFile = Join-Path $home_ 'larp-releases.json'
$script:larpInstalled = @(Get-LarpInstalled $script:larpRoot)
$script:larpReleases = @()
if (Test-Path -LiteralPath $script:larpCacheFile -PathType Leaf) {
    try {
        $cachedLarp = Get-Content -LiteralPath $script:larpCacheFile -Raw -Encoding UTF8 | ConvertFrom-Json
        $script:larpReleases = @($cachedLarp | Where-Object { $_ -and $_.tag -and (Test-LarpSafeTag ([string]$_.tag)) } | ForEach-Object {
            @{ tag = [string]$_.tag; date = [string]$_.date; prerelease = [bool]$_.prerelease }
        })
    } catch { }
}
$script:larpLatest = $null
function Update-LarpLatest {
    $l = Get-LarpLatestRelease $script:larpReleases
    $script:larpLatest = if ($l) { $l.tag } else { $null }
}
Update-LarpLatest
$script:larpOffline = $false
$script:larpFetching = $false
$script:larpInstallProc = $null
$script:larpNewer = $null
$script:larpCardKey = ''

$larpInner = New-Object Windows.Controls.StackPanel
$larpHead = New-Object Windows.Controls.DockPanel
$larpHead.Margin = '0,0,0,8'
$larpLabel = Text (T 'Versão do Larp' 'Larp version') 15 '#F6F1FA'
$larpChg = Text '' 12 '#2DE2C8'; $larpChg.VerticalAlignment = 'Bottom'; $larpChg.Margin = '14,0,0,1'
foreach ($c in $larpLabel, $larpChg) { [void]$larpHead.Children.Add($c) }
$larpWrap = New-Object Windows.Controls.WrapPanel
$larpNote = Text '' 12.5 '#A89FC0'; $larpNote.Margin = '0,2,0,8'
$larpActRow = New-Object Windows.Controls.WrapPanel
$larpOpen = New-Object Windows.Controls.Button
$larpOpen.Style = $win.Resources['Act']; $larpOpen.Content = T 'Abrir pasta do Larp' 'Open Larp folder'
$larpOpen.ToolTip = T 'Abre a pasta onde ficam as versões e o options.ini do Larp' 'Opens the folder with Larp versions and options.ini'
$larpOpen.Add_Click({ try { Open-Path $script:larpRoot } catch { Notice "$_" } })
[void]$larpActRow.Children.Add($larpOpen)
foreach ($c in $larpHead, $larpWrap, $larpNote, $larpActRow) { [void]$larpInner.Children.Add($c) }
$larpBox = New-Card $larpInner
$larpBox.ToolTip = T 'Escolha "Mais recente" para usar a última versão, ou fixe uma versão específica do Larp.' 'Pick "Latest" to use the newest version, or pin a specific Larp tag.'
$larpBox.Visibility = 'Collapsed'

function Refresh-LarpVersions {
    $script:busy = $true
    $larpWrap.Children.Clear()
    $instByTag = @{}
    foreach ($i in $script:larpInstalled) {
        if (-not $instByTag.ContainsKey($i.tag)) { $instByTag[$i.tag] = $i }
    }
    $relByTag = @{}
    foreach ($r in $script:larpReleases) {
        if (-not $relByTag.ContainsKey($r.tag)) { $relByTag[$r.tag] = $r }
    }
    # Always offer Latest first, then installed tags + up to 12 newest releases + pinned choice.
    $bLatest = New-Object Windows.Controls.RadioButton
    $sLatest = New-Object Windows.Controls.StackPanel; $sLatest.Orientation = 'Horizontal'
    [void]$sLatest.Children.Add((New-Object Windows.Controls.TextBlock -Property @{ Text = (T 'Mais recente' 'Latest') }))
    [void]$sLatest.Children.Add((New-Object Windows.Controls.TextBlock -Property @{ Text = ' ●'; FontSize = 8; Opacity = 0.55; VerticalAlignment = 'Center'; Margin = '2,1,0,0' }))
    $bLatest.Style = $win.Resources['Seg']; $bLatest.Content = $sLatest; $bLatest.Tag = 'latest'; $bLatest.GroupName = 'larpVersion'
    $bLatest.IsChecked = ($script:larpVersion -eq 'latest')
    $bLatest.ToolTip = if ($script:larpLatest) { (T 'Usa a versão mais recente: ' 'Uses the latest release: ') + $script:larpLatest } else { T 'Usa a versão mais recente disponível (ou a instalada se estiver offline).' 'Uses the newest available release (or the installed one if offline).' }
    $bLatest.Add_Checked({ if (-not $script:busy) { $script:larpVersion = 'latest'; Update; State } })
    [void]$larpWrap.Children.Add($bLatest)

    $tagSet = New-Object Collections.Generic.HashSet[string]([StringComparer]::OrdinalIgnoreCase)
    $tags = New-Object Collections.Generic.List[string]
    foreach ($i in $script:larpInstalled) { if ($tagSet.Add($i.tag)) { $tags.Add($i.tag) } }
    $added = 0
    foreach ($r in $script:larpReleases) {
        if ($added -ge 12) { break }
        if ($tagSet.Add($r.tag)) { $tags.Add($r.tag); $added++ }
    }
    if ($script:larpVersion -ne 'latest' -and $tagSet.Add($script:larpVersion)) { $tags.Add($script:larpVersion) }
    $sortedTags = Sort-LarpTags $tags.ToArray()
    foreach ($t in $sortedTags) {
        $isInst = $instByTag.ContainsKey($t)
        $b = New-Object Windows.Controls.RadioButton
        $b.Style = $win.Resources['Seg']
        $b.Content = if ($isInst) { "$t ✓" } else { $t }
        $b.Tag = $t; $b.GroupName = 'larpVersion'
        $b.IsChecked = ($script:larpVersion -eq $t)
        $tipParts = @()
        if ($relByTag.ContainsKey($t) -and $relByTag[$t].date) { $tipParts += $relByTag[$t].date }
        if ($isInst) { $tipParts += ((T 'Instalada em ' 'Installed at ') + $instByTag[$t].path) } else { $tipParts += (T 'Será baixada ao jogar' 'Will be downloaded on play') }
        $b.ToolTip = $tipParts -join ' · '
        $b.Add_Checked({ if (-not $script:busy) { $script:larpVersion = $this.Tag; Update; State } })
        [void]$larpWrap.Children.Add($b)
    }
    $script:busy = $false

    $larpChg.Text = if ($script:larpFetching) { T 'buscando versões no GitHub…' 'fetching versions from GitHub…' }
        elseif ($script:larpLatest) { (T 'mais recente: ' 'latest: ') + $script:larpLatest }
        elseif ($script:larpOffline) { T 'offline · apenas instaladas' 'offline · installed only' }
        else { '' }
    $newestInst = Get-LarpNewestInstalled $script:larpInstalled
    $instMsg = if ($newestInst) { (T 'Mais recente instalada: ' 'Newest installed: ') + $newestInst.tag + ' (' + $newestInst.path + '). ' } else { T 'Nenhuma versão instalada ainda (será baixada ao clicar em JOGAR). ' 'No version installed yet (will download when you press PLAY). ' }
    $larpNote.Text = $instMsg + (T 'Pasta do Larp: ' 'Larp folder: ') + $script:larpRoot + (T ' (options.ini, controls.ini e game-dir.txt são mantidos ao atualizar).' ' (options.ini, controls.ini and game-dir.txt carry over on update).')
    $larpOpen.IsEnabled = [bool](Test-Path -LiteralPath $script:larpRoot -PathType Container)
}
Refresh-LarpVersions

foreach ($o in $options) {
    $inner = New-Object Windows.Controls.StackPanel
    $box = New-Card $inner
    if ($tips[$o.id]) { $box.ToolTip = $tips[$o.id] }
    $head = New-Object Windows.Controls.DockPanel
    $head.Margin = '0,0,0,8'
    $label = Text $o.label 15 '#F6F1FA'
    $chg = Text '' 12 '#FF9A8A'; $chg.VerticalAlignment = 'Bottom'; $chg.Margin = '14,0,0,1'
    foreach ($c in $label, $chg) { [void]$head.Children.Add($c) }
    $wrap = New-Object Windows.Controls.WrapPanel
    $note = Text '' 12.5 '#A89FC0'
    $def = Def $o
    $buttons = foreach ($v in $o.values) {
        $b = New-Object Windows.Controls.RadioButton
        # the default carries a small dot, the same in every row
        $s = New-Object Windows.Controls.StackPanel; $s.Orientation = 'Horizontal'
        [void]$s.Children.Add((New-Object Windows.Controls.TextBlock -Property @{ Text = $v[1] }))
        if ($v[0] -eq $def) { [void]$s.Children.Add((New-Object Windows.Controls.TextBlock -Property @{ Text = ' ●'; FontSize = 8; Opacity = 0.55; VerticalAlignment = 'Center'; Margin = '2,1,0,0' })) }
        $b.Style = $win.Resources['Seg']; $b.Content = $s; $b.Tag = @($o.id, $v[0]); $b.GroupName = $o.id
        $b.Add_Checked({ if (-not $script:busy) { Pick $this.Tag[0] $this.Tag[1] } })
        [void]$wrap.Children.Add($b)
        $b
    }
    foreach ($c in $head, $wrap, $note) { [void]$inner.Children.Add($c) }
    [void]$ui.Body.Children.Add($box)
    if ($o.id -eq 'engine') { [void]$ui.Body.Children.Add($larpBox) }
    $rows[$o.id] = @{ box = $box; note = $note; chg = $chg; buttons = @($buttons) }
}

function New-Act([string]$text, [string]$tip) {
    $b = New-Object Windows.Controls.Button
    $b.Style = $win.Resources['Act']; $b.Content = $text
    if ($tip) { $b.ToolTip = $tip }
    $b
}
# --- the Controles tab's keys: each control of the pad with the key that works it. Click the key, press the new one.
$script:capturing = $null
$script:keyMsg = ''
$keyRows = @{}
function Refresh-Keys {
    $name = @{}
    foreach ($d in $keyDefs) { $name[$d.v] = $keyGroups[$d.g] + ': ' + $d.l }
    foreach ($d in $keyDefs) {
        $r = $keyRows[$d.v]
        $vk = $keys[$d.v]
        $r.key.Content = if ($script:capturing -eq $d.v) { T 'Aperte uma tecla…' 'Press a key…' } else { Key-Name $vk }
        $r.key.BorderBrush = Brush $(if ($script:capturing -eq $d.v) { '#2DE2C8' } else { '#4A3A78' })
        $r.reset.IsEnabled = $vk -ne $d.d
        $same = @($keyDefs | Where-Object { $_.v -ne $d.v -and $keys[$_.v] -eq $vk })
        # one note: the warning in orange, else what the default is
        $r.note.Text = if ($same) { (T 'Também faz: ' 'Also does: ') + $name[$same[0].v] + $(if ($same.Count -gt 1) { " (+$($same.Count - 1))" } else { '' }) } elseif ($vk -ne $d.d) { (T 'padrão: ' 'default: ') + (Key-Name $d.d) } else { '' }
        $r.note.Foreground = Brush $(if ($same) { '#FFB067' } else { '#A89FC0' })
    }
    $keyMsgText.Text = if ($script:capturing) { T 'Aperte a tecla nova. Esc cancela.' 'Press the new key. Esc cancels.' } else { $script:keyMsg }
    $keyMsgText.Visibility = if ($keyMsgText.Text) { 'Visible' } else { 'Collapsed' }
    $keysReset.IsEnabled = @($keyDefs | Where-Object { $keys[$_.v] -ne $_.d }).Count -gt 0
}
function Set-Key([string]$var, [int]$vk) {
    $keys[$var] = $vk
    $script:capturing = $null
    $script:keyMsg = ''
    Write-Controls
    Refresh-Keys
}
$keyIn = New-Object Windows.Controls.StackPanel
$keyHead = New-Object Windows.Controls.DockPanel
$keyHead.Margin = '0,6,0,4'
$keysReset = New-Act (T 'Restaurar teclas' 'Restore keys') (T 'Volta todas as teclas para o padrão' 'Puts every key back to its default')
$keysReset.Add_Click({ foreach ($d in $keyDefs) { $keys[$d.v] = $d.d }; $script:capturing = $null; $script:keyMsg = ''; Write-Controls; Refresh-Keys })
[System.Windows.Controls.DockPanel]::SetDock($keysReset, 'Right')
[void]$keyHead.Children.Add($keysReset)
[void]$keyHead.Children.Add((Text (T 'Teclas do teclado' 'Keyboard keys') 15 '#F6F1FA'))
$keyHelp = Text (T 'Clique na tecla de uma ação e aperte a nova. Os botões são os do controle do console; os avisos na tela passam a mostrar a tecla escolhida. Duas ações na mesma tecla acontecem juntas: o aviso fica em laranja.' 'Click an action''s key and press the new one. The buttons are the console pad''s; the on-screen prompts show the key you pick. Two actions on one key happen together: the warning shows in orange.') 12.5 '#A89FC0'
$keyHelp.Margin = '0,0,0,8'
$keyMsgText = Text '' 12.5 '#FFB067'
$keyMsgText.Margin = '0,0,0,8'
foreach ($c in $keyHead, $keyHelp, $keyMsgText) { [void]$keyIn.Children.Add($c) }
$lastGroup = -1
foreach ($d in $keyDefs) {
    if ($d.g -ne $lastGroup) {
        $lastGroup = $d.g
        $gh = Text $keyGroups[$d.g] 13 '#D4CCE6'; $gh.Margin = '0,12,0,4'
        [void]$keyIn.Children.Add($gh)
    }
    $grid = New-Object Windows.Controls.Grid
    foreach ($w in 250, 180, 96, 0) {
        $col = New-Object Windows.Controls.ColumnDefinition
        $col.Width = if ($w) { New-Object Windows.GridLength($w) } else { New-Object Windows.GridLength(1, 'Star') }
        [void]$grid.ColumnDefinitions.Add($col)
    }
    $grid.Margin = '0,2,0,2'
    $lab = Text $d.l 13.5 '#F6F1FA'; $lab.VerticalAlignment = 'Center'
    $kb = New-Act '' (T 'Clique e aperte a tecla nova' 'Click and press the new key'); $kb.Tag = $d.v; $kb.HorizontalAlignment = 'Left'; $kb.MinWidth = 170
    $kb.Add_Click({ $script:capturing = $this.Tag; $script:keyMsg = ''; Refresh-Keys })
    $rb = New-Act (T 'Padrão' 'Default') (T 'Volta esta tecla ao padrão' 'Puts this key back to its default'); $rb.Tag = $d.v
    $rb.Add_Click({ $v = $this.Tag; Set-Key $v (@($keyDefs | Where-Object { $_.v -eq $v })[0].d) })
    $nt = Text '' 12 '#A89FC0'; $nt.VerticalAlignment = 'Center'; $nt.Margin = '8,0,0,0'
    $i = 0
    foreach ($c in $lab, $kb, $rb, $nt) { [System.Windows.Controls.Grid]::SetColumn($c, $i); [void]$grid.Children.Add($c); $i++ }
    [void]$keyIn.Children.Add($grid)
    $keyRows[$d.v] = @{ key = $kb; reset = $rb; note = $nt }
}
$keyBox = New-Card $keyIn; $keyBox.Visibility = 'Collapsed'
[void]$ui.Body.Children.Add($keyBox)
Refresh-Keys

# --- the Pastas tab: each folder with what it is, where it points, whether it fits, and the buttons to change it.
$script:notice = $null
function Notice([string]$text) { $script:notice = @{ text = $text; until = (Get-Date).AddSeconds(25) }; State }
function Refresh-Folders {
    foreach ($f in $script:Folders) {
        $r = $frows[$f.key]
        $v = Folder-Value $f
        $c = Folder-Check $f $v
        $set = [bool](Local-Raw $f.key)
        $r.path.Text = if ($v) { $v + $(if (-not $set -and $f.kind -ne 'game') { T '   (padrão)' '   (default)' } else { '' }) } else { T '(não definida)' '(not set)' }
        $msg = $c.msg
        if ([Environment]::GetEnvironmentVariable($f.key)) { $msg += ' ' + (T 'Atenção: esta pasta está fixada por uma variável do Windows; trocar aqui só vale depois de apagá-la.' 'Note: this folder is fixed by a Windows variable; a change here only counts once it is removed.') }
        $r.status.Text = $msg
        $r.status.Foreground = Brush $(if ($c.ok) { '#5FEAB4' } else { '#FFB067' })
        $r.open.IsEnabled = [bool]($v -and (Test-Path -LiteralPath $v -PathType Container))
        if ($r.reset) { $r.reset.IsEnabled = $set }
    }
}
function Change-Folder($f) {
    $cur = Folder-Value $f
    $p = Pick-Folder ($f.label + ': ' + $f.what) $cur
    if (-not $p) { return }
    $c = Folder-Check $f $p
    if (-not $c.ok) { [void][Windows.MessageBox]::Show($c.msg, $f.label, 'OK', 'Warning'); return }
    if (($f.kind -in 'data', 'cache') -and $cur -and $p -ne $cur -and (Test-Path -LiteralPath $cur -PathType Container)) {
        $ask = T 'O que já está na pasta antiga (saves incluídos) não é movido para a nova. Se quiser manter, copie a pasta antiga para a nova antes. Trocar mesmo assim?' 'What is in the old folder (saves included) is not moved to the new one. To keep it, copy the old folder to the new one first. Change anyway?'
        if ([Windows.MessageBox]::Show($ask, $f.label, 'YesNo', 'Warning') -ne 'Yes') { return }
    }
    Local-Set $f.key $p
    Refresh-Folders; State
}
function Open-Path([string]$path) { if ($path) { Start-Process explorer.exe -ArgumentList ('"' + $path + '"') } }
function Start-NvidiaDownload {
    $s = "$root\scripts\get-nvidia-sdks.ps1" -replace "'", "''"
    # The unlocker is not NVIDIA's: only a yes that names it fetches it.
    $more = ''
    $card = if ($now.card) { $now.card } else { @($cards | Where-Object { $_ -like 'NVIDIA*' }) + $cards | Select-Object -First 1 }
    if ((Get-FgCard $card).arch -in 'ampere', 'turing' -and (Get-MfgUnlock) -ne '0' -and -not (Test-MfgUnlockerFile (Get-MfgUnlockerPath))) {
        $ask = T 'Para a geração de quadros nesta RTX 30/20 falta também o MFG Unlocker 1.7.3, de dashdogy (licença MIT, não oficial, não é da NVIDIA), do GitHub dele (6 MB). Baixar o MFG Unlocker?' 'Frame generation on this RTX 30/20 card also needs MFG Unlocker 1.7.3, by dashdogy (MIT licence, unofficial, not NVIDIA''s), from its GitHub (6 MB). Download MFG Unlocker?'
        if ([Windows.MessageBox]::Show($ask, "Butuca's Build", 'YesNo', 'Question', 'No') -eq 'Yes') { $more = ' -Unlocker' } else { Set-MfgDeclined }
    }
    [void](Start-Process powershell -ArgumentList '-NoProfile', '-ExecutionPolicy', 'Bypass', '-Command', "& '$s'$more; Read-Host 'Enter'")
    Notice (T 'Baixando os arquivos da NVIDIA numa janela. Quando ela terminar, volte aqui.' 'Downloading NVIDIA''s files in a window. When it ends, come back here.')
}
function Start-XessDownload {
    if ($script:xessFetch -and -not $script:xessFetch.HasExited) { return }
    $s = Join-Path $root 'scripts\xess\fetch.ps1'
    $script:xessFetch = Start-Process powershell.exe -ArgumentList '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', ('"' + $s + '"') -WorkingDirectory $root -PassThru
    Notice (T 'Baixando o Intel XeSS-FG 3.0.2. O launcher verifica os arquivos ao terminar.' 'Downloading Intel XeSS-FG 3.0.2. The launcher checks the files when it finishes.')
}
function Copy-Diagnostic {
    $off = @($options | Where-Object { $now[$_.id] -ne (Def $_) } | ForEach-Object { "$($_.id)=$($now[$_.id])" })
    $newestLarp = Get-LarpNewestInstalled $script:larpInstalled
    $larpInfo = "engine=$($now.engine), version=$($script:larpVersion), installed=" + $(if ($newestLarp) { $newestLarp.tag } else { 'none' }) + ', root=' + (Mask $script:larpRoot)
    $extra = @('panel choices off default: ' + $(if ($off) { $off -join ', ' } else { 'none' }), ('panel language: ' + $(if ($pt) { 'pt' } else { 'en' })), "larp: $larpInfo")
    [Windows.Clipboard]::SetText((Get-Diagnostic $extra))
    Notice (T 'Diagnóstico copiado. Cole na conversa com quem está ajudando.' 'Diagnostic copied. Paste it in the chat with whoever is helping.')
}

$folderBox = New-Object Windows.Controls.StackPanel
$folderBox.Visibility = 'Collapsed'
$frows = @{}
foreach ($f in $script:Folders) {
    $box = New-Object Windows.Controls.StackPanel
    $what = Text $f.what 12.5 '#A89FC0'; $what.Margin = '0,2,0,6'
    $path = Text '' 13 '#D4CCE6'; $path.FontFamily = 'Consolas'; $path.Margin = '0,0,0,2'
    $st = Text '' 12.5 '#5FEAB4'; $st.Margin = '0,0,0,8'
    $row = New-Object Windows.Controls.WrapPanel
    $change = New-Act (T 'Trocar...' 'Change...') (T 'Escolher outra pasta' 'Pick another folder'); $change.Tag = $f
    $open = New-Act (T 'Abrir pasta' 'Open folder') (T 'Abrir esta pasta no Explorer' 'Open this folder in Explorer'); $open.Tag = $f
    $change.Add_Click({ try { Change-Folder $this.Tag } catch { Notice "$_" } })
    $open.Add_Click({ try { Open-Path (Folder-Value $this.Tag) } catch { Notice "$_" } })
    [void]$row.Children.Add($change); [void]$row.Children.Add($open)
    $reset = $null
    if ($f.kind -ne 'game') {
        $reset = New-Act (T 'Voltar ao padrão' 'Back to default') (T 'Esquecer a escolha e usar o lugar padrão' 'Forget the choice and use the default place'); $reset.Tag = $f
        $reset.Add_Click({ Local-Clear $this.Tag.key; Refresh-Folders; State })
        [void]$row.Children.Add($reset)
    }
    foreach ($c in (Text $f.label 15 '#F6F1FA'), $what, $path, $st, $row) { [void]$box.Children.Add($c) }
    [void]$folderBox.Children.Add((New-Card $box))
    $frows[$f.key] = @{ path = $path; status = $st; open = $open; reset = $reset }
}
$help = Text (T 'Ajuda' 'Help') 15 '#F6F1FA'; $help.Margin = '0,6,0,2'
$helpText = Text (T 'Se algo der errado, aperte Copiar diagnóstico e cole o texto na conversa com quem está ajudando (uma pessoa ou uma IA). O texto não leva o seu nome de usuário. Nunca envie arquivos do jogo nem a pasta do título.' 'If something goes wrong, press Copy diagnostic and paste the text in the chat with whoever is helping (a person or an AI). The text leaves out your user name. Never send game files or the title folder.') 12.5 '#A89FC0'
$helpText.Margin = '0,2,0,8'
$helpRow = New-Object Windows.Controls.WrapPanel
$bDiag = New-Act (T 'Copiar diagnóstico' 'Copy diagnostic') (T 'Põe na área de transferência um texto curto com o que um ajudante precisa saber' 'Puts a short text on the clipboard with what a helper needs to know')
$bDiag.Add_Click({ try { Copy-Diagnostic } catch { Notice "$_" } })
$bHelp = New-Act (T 'Abrir AJUDA' 'Open HELP') (T 'O guia com os problemas mais comuns e onde fica cada ajuste (AJUDA.md)' 'The guide with the most common problems and where each setting lives (HELP.md)')
$bHelp.Add_Click({ $h = Join-Path $root $(if ($pt) { 'AJUDA.md' } else { 'HELP.md' }); if (Test-Path $h) { Start-Process notepad.exe -ArgumentList ('"' + $h + '"') } else { Notice (T 'AJUDA.md não está nesta pasta.' 'HELP.md is not in this folder.') } })
$bLogs = New-Act (T 'Abrir pasta dos logs' 'Open logs folder') (T 'Onde ficam as mensagens da última partida (last-run.log)' 'Where the last game''s messages are kept (last-run.log)')
$bLogs.Add_Click({ $d = Split-Path $script:RunLog; [void](New-Item -ItemType Directory -Force $d); Open-Path $d })
$bNv = New-Act (T 'Baixar arquivos da NVIDIA' 'Download NVIDIA files') (T 'Baixa da NVIDIA os arquivos do DLSS (uns 70 MB)' 'Downloads NVIDIA''s DLSS files (about 70 MB)')
$bNv.Add_Click({ try { Start-NvidiaDownload } catch { Notice "$_" } })
foreach ($c in $bDiag, $bHelp, $bLogs, $bNv) { [void]$helpRow.Children.Add($c) }
$helpBox = New-Object Windows.Controls.StackPanel
foreach ($c in $help, $helpText, $helpRow) { [void]$helpBox.Children.Add($c) }
[void]$folderBox.Children.Add((New-Card $helpBox))
[void]$ui.Body.Children.Add($folderBox)
Refresh-Folders

# --- the start
$runner = if ($env:VICTORY_RUNNER) { $env:VICTORY_RUNNER } else { "$root\target\release\victory.exe" }
$script:failed = $null
$script:rtx = [bool]($cards -match 'NVIDIA.*RTX')
$script:osOk = [Environment]::OSVersion.Version.Build -ge 22000
$script:oldDriver = $false
try {
    $g = Get-CimInstance Win32_VideoController | Where-Object { $_.Name -like 'NVIDIA*' } | Select-Object -First 1
    if ($g.DriverDate) { $script:oldDriver = ((Get-Date) - [datetime]$g.DriverDate).TotalDays -gt 400 }
} catch { }
# The status strip over the tabs: one chip per fact about this PC, with a dot (green fine, amber worth a look, red stops the game).
$ramGb = try { [math]::Round((Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory / 1GB) } catch { 0 }
$chips = [ordered]@{}
foreach ($k in 'gpu', 'driver', 'ram', 'folders', 'build') {
    $dot = New-Object Windows.Shapes.Ellipse -Property @{ Width = 8; Height = 8; Margin = '0,1,7,0'; VerticalAlignment = 'Center' }
    $txt = Text '' 12.5 '#D4CCE6'; $txt.TextWrapping = 'NoWrap'; $txt.VerticalAlignment = 'Center'
    $sp = New-Object Windows.Controls.StackPanel -Property @{ Orientation = 'Horizontal' }
    [void]$sp.Children.Add($dot); [void]$sp.Children.Add($txt)
    $bd = New-Object Windows.Controls.Border -Property @{ Child = $sp; CornerRadius = '12'; Padding = '10,4'; Margin = '0,0,8,0'; BorderThickness = '1' }
    $bd.Background = Brush '#171030'; $bd.BorderBrush = Brush '#2E2250'
    [void]$ui.Strip.Children.Add($bd)
    $chips[$k] = @{ dot = $dot; text = $txt }
}
function Chip($k, [string]$state, [string]$text) {
    $chips[$k].dot.Fill = Brush $(switch ($state) { 'ok' { '#3DDC97' } 'warn' { '#FFB067' } default { '#FF5C7A' } })
    $chips[$k].text.Text = $text
}
function Update-Strip($pr, $built) {
    $gpu = @($cards | Where-Object { $_ -like 'NVIDIA*' })[0]; if (-not $gpu) { $gpu = $cards[0] }
    Chip 'gpu' $(if ($script:rtx) { 'ok' } else { 'bad' }) $(if ($gpu) { $gpu -replace 'NVIDIA GeForce |\(TM\)', '' } else { T 'Sem placa' 'No card' })
    Chip 'driver' $(if ($script:oldDriver) { 'warn' } else { 'ok' }) $(if ($script:oldDriver) { T 'Driver antigo' 'Old driver' } else { 'Driver' })
    Chip 'ram' $(if ($ramGb -ge 16) { 'ok' } else { 'warn' }) "$ramGb GB RAM"
    Chip 'folders' $(if ($pr -and $pr.folders) { 'bad' } else { 'ok' }) $(if ($pr -and $pr.folders) { T 'Pastas' 'Folders' } else { T 'Pastas ok' 'Folders ok' })
    if ($now.engine -eq 'larp') {
        $inst = Get-LarpNewestInstalled $script:larpInstalled
        Chip 'build' $(if ($inst) { 'ok' } else { 'warn' }) $(if ($inst) { "Larp $($inst.tag)" } else { T 'Larp (baixar)' 'Larp (fetch)' })
    } else {
        Chip 'build' $(if ($built) { 'ok' } else { 'bad' }) $(if ($built) { T 'Programa pronto' 'Built' } else { T 'Falta compilar' 'Not built' })
    }
}
# Free RAM before the game starts: the shared check of scripts/memcheck.ps1 (also used by setup.ps1), at most every 5 s.
$script:ramAt = [datetime]::MinValue; $script:ramText = $null
function Get-RamNote {
    if ((Get-Date) -lt $script:ramAt.AddSeconds(5)) { return $script:ramText }
    $script:ramAt = Get-Date; $script:ramText = $null
    try { $c = Get-MemoryCheck; if (-not $c.ok) { $script:ramText = $c.text } } catch { }
    $script:ramText
}
# The first thing that stops the game or is worth saying, as @{ text; label; act; folders }, or $null. Only a missing exe or an unfit game
# folder stops the PLAY button; the rest is said and a button offers the fix.
function Get-Problem {
    if ($now.engine -eq 'larp') {
        $hasLarpGameDir = [bool](@($script:larpInstalled | Where-Object { Test-Path -LiteralPath (Join-Path $_.path 'game-dir.txt') -PathType Leaf }).Count -gt 0)
        $gameF = $script:Folders | Where-Object { $_.kind -eq 'game' } | Select-Object -First 1
        if (-not $hasLarpGameDir -and $gameF) {
            $gc = Folder-Check $gameF (Folder-Value $gameF)
            if (-not $gc.ok) { return @{ folders = $true; text = $gameF.label + ': ' + $gc.msg; label = (T 'Abrir a aba Pastas' 'Open the Folders tab'); act = { $ui.Tabs.Children[5].IsChecked = $true } } }
        }
        if (-not $script:osOk) { return @{ text = T 'Este programa precisa do Windows 11. Atualize o Windows.' 'This needs Windows 11. Update Windows.' } }
        if (-not $script:rtx) { return @{ text = T 'Não achei uma placa NVIDIA RTX. Este programa só roda em placa RTX; se você tem uma, instale o driver da NVIDIA.' 'No NVIDIA RTX card found. This only runs on an RTX card; if you have one, install NVIDIA''s driver.'; label = (T 'Abrir a página de drivers da NVIDIA' 'Open NVIDIA''s driver page'); act = { Start-Process 'https://www.nvidia.com/drivers' } } }
        if (-not (Running)) { $ram = Get-RamNote; if ($ram) { return @{ text = $ram } } }
        if ($script:oldDriver) { return @{ text = T 'O driver da NVIDIA tem mais de um ano. Se der erro ou ficar lento, atualize.' 'The NVIDIA driver is over a year old. If you get errors or slowness, update it.'; label = (T 'Abrir a página de drivers da NVIDIA' 'Open NVIDIA''s driver page'); act = { Start-Process 'https://www.nvidia.com/drivers' } } }
        return $null
    }
    if (-not (Test-Path $runner)) {
        return @{ text = $(if ($prebuilt) { T 'Faltam arquivos do programa (target\release\victory.exe). O antivírus pode tê-lo removido: descompacte o zip de novo.' 'Program files are missing (target\release\victory.exe). An antivirus may have removed it: unzip the package again.' } else { T 'Falta compilar: cargo build --release --locked -p victory' 'Not built: cargo build --release --locked -p victory' }) }
    }
    foreach ($f in $script:Folders) {
        if ($f.kind -ne 'game') { continue }
        $c = Folder-Check $f (Folder-Value $f)
        if (-not $c.ok) { return @{ folders = $true; text = $f.label + ': ' + $c.msg; label = (T 'Abrir a aba Pastas' 'Open the Folders tab'); act = { $ui.Tabs.Children[5].IsChecked = $true } } }
    }
    if (-not $script:osOk) { return @{ text = T 'Este programa precisa do Windows 11. Atualize o Windows.' 'This needs Windows 11. Update Windows.' } }
    if (-not $script:rtx) { return @{ text = T 'Não achei uma placa NVIDIA RTX. Este programa só roda em placa RTX; se você tem uma, instale o driver da NVIDIA.' 'No NVIDIA RTX card found. This only runs on an RTX card; if you have one, install NVIDIA''s driver.'; label = (T 'Abrir a página de drivers da NVIDIA' 'Open NVIDIA''s driver page'); act = { Start-Process 'https://www.nvidia.com/drivers' } } }
    if (($now.fg -like 'xess*' -or ($now.sr -eq 'xess' -and $now.dlss -ne 'off')) -and -not (Test-XessFiles)) {
        if ($script:xessFetch -and -not $script:xessFetch.HasExited) { return @{ xess = $true; text = T 'Baixando o Intel XeSS-FG 3.0.2...' 'Downloading Intel XeSS-FG 3.0.2...' } }
        $problem = @{ xess = $true; text = T 'Faltam arquivos válidos do Intel XeSS 3.0.2: libxess.dll (SR), libxess_fg.dll e libxell.dll (FG), conforme a seleção. Confira VICTORY_XESS_DIR.' 'Valid Intel XeSS 3.0.2 files are missing: libxess.dll (SR), libxess_fg.dll and libxell.dll (FG), according to the selection. Check VICTORY_XESS_DIR.' }
        if (-not (Local 'VICTORY_XESS_DIR') -and (Test-Path -LiteralPath (Join-Path $root 'scripts\xess\fetch.ps1'))) {
            $problem.label = T 'Baixar Intel XeSS-FG' 'Download Intel XeSS-FG'
            $problem.act = { Start-XessDownload }
        }
        return $problem
    }
    if ($now.fg -notlike 'xess*' -and $now.sr -ne 'xess' -and -not $sdk -and ($now.console -eq 'series-x' -or $prebuilt) -and $now.dlss -ne 'off') { return @{ text = T 'Faltam os arquivos da NVIDIA para o DLSS (uns 70 MB). Eles são baixados ao jogar; dá para baixar agora.' 'NVIDIA''s DLSS files are missing (about 70 MB). They are fetched when you play; you can fetch them now.'; label = (T 'Baixar arquivos da NVIDIA agora' 'Download NVIDIA files now'); act = { Start-NvidiaDownload } } }
    if (-not (Running)) { $ram = Get-RamNote; if ($ram) { return @{ text = $ram } } }
    # Compatibility selections are internal diagnostics, not player settings.
    # The bundled inputs are sufficient to start; an absent optional shader
    # selection does not mean the user has turned a setting off.
    if ($script:oldDriver) { return @{ text = T 'O driver da NVIDIA tem mais de um ano. Se der erro ou ficar lento, atualize.' 'The NVIDIA driver is over a year old. If you get errors or slowness, update it.'; label = (T 'Abrir a página de drivers da NVIDIA' 'Open NVIDIA''s driver page'); act = { Start-Process 'https://www.nvidia.com/drivers' } } }
    $null
}
$script:fixAct = $null
function Running { @(Get-Process victory, larp -ErrorAction SilentlyContinue).Count -gt 0 }
$script:started = $null

# --- a newer version: the branch this clone follows is asked of its remote once, in a job beside the window (git ls-remote).
# Its head not in this checkout means a newer one; the button pulls it and builds again in a console of its own.
# Without git or a .git folder (a zip download) nothing is asked.
$AskNewer = { param($r)
    $ErrorActionPreference = 'Continue'
    $up = git -C $r rev-parse --abbrev-ref '@{upstream}' 2>$null
    if (-not $up) { return }
    $remote, $branch = "$up" -split '/', 2
    $sha = ("$(git -C $r ls-remote $remote "refs/heads/$branch" 2>$null)" -split '\s+')[0]
    if (-not $sha) { return }
    git -C $r merge-base --is-ancestor $sha HEAD 2>$null
    if ($LASTEXITCODE -ne 0) { $sha }
}
$script:ask = if (-not $Shot -and (Test-Path "$root\.git") -and (Get-Command git -ErrorAction SilentlyContinue)) { Start-Job -ScriptBlock $AskNewer -ArgumentList $root }
$script:newer = $null
$script:updating = $null
function Set-UpdateCard($title, $badge, $sub, $tip, $target = $null) {
    $root = New-Object Windows.Controls.StackPanel
    $top = New-Object Windows.Controls.DockPanel
    $top.LastChildFill = $true
    $arrow = New-Object Windows.Controls.TextBlock
    $arrow.Text = [char]0x2192
    $arrow.Foreground = [Windows.Media.BrushConverter]::new().ConvertFromString('#FF7AA8')
    $arrow.FontSize = 14
    $arrow.FontWeight = 'Bold'
    $arrow.VerticalAlignment = 'Center'
    $arrow.Margin = '8,0,0,0'
    [Windows.Controls.DockPanel]::SetDock($arrow, 'Right')
    [void]$top.Children.Add($arrow)

    $left = New-Object Windows.Controls.WrapPanel
    $left.Orientation = 'Horizontal'
    $dot = New-Object Windows.Shapes.Ellipse
    $dot.Width = 7; $dot.Height = 7
    $dot.Fill = [Windows.Media.BrushConverter]::new().ConvertFromString('#2DE2C8')
    $dot.VerticalAlignment = 'Center'
    $dot.Margin = '0,0,7,0'
    [void]$left.Children.Add($dot)

    $t = New-Object Windows.Controls.TextBlock
    $t.Text = $title
    $t.FontSize = 13
    $t.FontWeight = 'SemiBold'
    $t.Foreground = [Windows.Media.BrushConverter]::new().ConvertFromString('#F6F1FA')
    $t.VerticalAlignment = 'Center'
    [void]$left.Children.Add($t)

    if ($badge) {
        $pill = New-Object Windows.Controls.Border
        $pill.Background = [Windows.Media.BrushConverter]::new().ConvertFromString('#2A1238')
        $pill.BorderBrush = [Windows.Media.BrushConverter]::new().ConvertFromString('#6B2858')
        $pill.BorderThickness = 1
        $pill.CornerRadius = 6
        $pill.Padding = '6,1,6,2'
        $pill.Margin = '7,0,0,0'
        $pill.VerticalAlignment = 'Center'
        $bt = New-Object Windows.Controls.TextBlock
        $bt.Text = $badge
        $bt.FontSize = 11
        $bt.FontWeight = 'SemiBold'
        $bt.Foreground = [Windows.Media.BrushConverter]::new().ConvertFromString('#FF8BB8')
        $pill.Child = $bt
        [void]$left.Children.Add($pill)
    }
    [void]$top.Children.Add($left)
    [void]$root.Children.Add($top)

    if ($sub) {
        $st = New-Object Windows.Controls.TextBlock
        $st.Text = $sub
        $st.TextWrapping = 'Wrap'
        $st.FontSize = 11.5
        $st.Foreground = [Windows.Media.BrushConverter]::new().ConvertFromString('#A89FC0')
        $st.Margin = '14,4,0,0'
        [void]$root.Children.Add($st)
    }
    $btn = if ($target) { $target } else { $ui.Upd }
    $btn.Content = $root
    $btn.ToolTip = if ($tip) { $tip } else { $null }
}
Set-UpdateCard (T 'Atualização disponível' 'Update available') $null (T 'Clique para baixar e compilar' 'Click to pull and build') $null

# --- a release package (target\release\PREBUILT, no .git): the latest GitHub release is asked once, in a job beside the window.
# Silent when offline, rate limited or anything else goes wrong. Newer = another tag, published after this package's files.
$script:rel = $null
$AskRelease = { param($pre)
    $ErrorActionPreference = 'Stop'
    try {
        $have = ((Get-Content $pre | Where-Object { $_ -like 'tag=*' } | Select-Object -First 1) -replace '^tag=', '').Trim()
        $r = Invoke-RestMethod 'https://api.github.com/repos/lennix1337/butucas-build/releases/latest' -UserAgent 'butucas-build-launcher' -TimeoutSec 5
        $when = [datetime]::Parse([string]$r.published_at, [Globalization.CultureInfo]::InvariantCulture).ToUniversalTime()
        if ($r.tag_name -and $r.tag_name -ne $have -and $when -gt (Get-Item $pre).LastWriteTimeUtc) {
            $note = ((([string]$r.body) -split '\r?\n' | ForEach-Object { $_.Trim() } | Where-Object { $_ -match '^(Changes|What''s new|Novidades):' }) | Select-Object -First 1)
            @{ tag = [string]$r.tag_name; note = [string]$note }
        }
    } catch { }
}
$preFile = Join-Path $root 'target\release\PREBUILT'
$script:askRel = if ($Shot -and $env:VICTORY_PANEL_FAKE_REL) { $script:rel = @{ tag = $env:VICTORY_PANEL_FAKE_REL; note = 'Fake note for the picture.' }; $null }
    elseif (-not $Shot -and $prebuilt -and -not (Test-Path "$root\.git")) { Start-Job -ScriptBlock $AskRelease -ArgumentList $preFile }

# --- Larp releases: fetched once in a background job beside the window (offline-safe; cached in larp-releases.json).
$AskLarp = { param($larpScript)
    $ErrorActionPreference = 'Stop'
    try {
        . $larpScript
        $rels = @(Get-LarpReleases | ForEach-Object { @{ tag = [string]$_.tag; date = [string]$_.date; prerelease = [bool]$_.prerelease } })
        @{ ok = $true; releases = $rels }
    } catch {
        @{ ok = $false; releases = @() }
    }
}
$script:askLarp = if (-not $Shot) { $script:larpFetching = $true; Start-Job -ScriptBlock $AskLarp -ArgumentList (Join-Path $PSScriptRoot 'larp.ps1') } else { $null }
if ($script:larpFetching -and -not $script:larpLatest) { Refresh-LarpVersions }
function Start-LarpInstall([string]$tag) {
    if (-not (Test-LarpSafeTag $tag)) { throw "Invalid Larp tag: $tag" }
    if (Running) { $script:notice = @{ text = (T 'O jogo está aberto. Feche o jogo antes de instalar.' 'The game is running. Close it before installing.'); until = (Get-Date).AddSeconds(8) }; State; return }
    $s = (Join-Path $PSScriptRoot 'larp.ps1') -replace "'", "''"
    $doneMsg = (T 'Enter para fechar' 'Press Enter to close') -replace "'", "''"
    $cmd = "try { & '$s' -Install '$tag' } catch { Write-Host `$_.Exception.Message -ForegroundColor Red }; Write-Host ''; Read-Host '$doneMsg' | Out-Null"
    $script:larpInstallProc = Start-Process powershell.exe -ArgumentList '-NoProfile', '-ExecutionPolicy', 'Bypass', '-Command', $cmd -WorkingDirectory $root -PassThru
    Notice (T "Instalando Larp $tag numa janela..." "Installing Larp $tag in a window...")
}
function Start-ReleaseUpdate {
    if (Running) { $script:notice = @{ text = (T 'O jogo está aberto. Feche o jogo antes de atualizar.' 'The game is running. Close it before updating.'); until = (Get-Date).AddSeconds(8) }; State; return }
    $tag = [string]$script:rel.tag
    if ($tag -notmatch '^[A-Za-z0-9._-]+$' -or $tag.Contains('..')) { throw "Invalid release tag: $tag" }
    # The updater runs from a unique folder under %TEMP%: it replaces this panel's own files, so it waits for the panel to close and reopens it.
    $dir = Join-Path ([IO.Path]::GetTempPath()) ('butucas-update-' + [guid]::NewGuid().ToString('N'))
    [void](New-Item -ItemType Directory -Force -Path $dir)
    $copy = Join-Path $dir 'self-update.ps1'
    Copy-Item (Join-Path $PSScriptRoot 'self-update.ps1') $copy -Force
    [void](Start-Process powershell.exe -ArgumentList '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', ('"' + $copy + '"'), '-Root', ('"' + $root + '"'), '-Tag', $tag, '-WaitPid', $PID -PassThru)
    $script:rel = $null
    $win.Close()
}
function Start-Update {
    if ($script:rel) { Start-ReleaseUpdate; return }
    $lines = @('@echo off', 'chcp 65001 >nul', 'title Butuca''s Build', ('cd /d "' + $root + '"'))
    $sdkDir = Local 'VICTORY_DLSS_SDK'
    if ($sdkDir) { $lines += 'set "VICTORY_DLSS_SDK=' + $sdkDir + '"' }
    . (Join-Path $PSScriptRoot 'replace-pack.ps1')
    $packSays = Set-ReplacePack (Local 'VICTORY_DATA_DIR')
    if ($env:VICTORY_REPLACE_PACK_DIR) { $lines += 'set "VICTORY_REPLACE_PACK_DIR=' + $env:VICTORY_REPLACE_PACK_DIR + '"' }
    $lines += ('echo ' + $packSays)
    $lines += 'git pull --ff-only || goto fail', 'cargo build --release --locked -p victory || goto fail'
    $lines += ('echo ' + (T 'Pronto: pode fechar esta janela.' 'Done: you may close this window.')), 'pause', 'exit /b 0'
    $lines += ':fail', ('echo ' + (T 'A atualização falhou: veja acima.' 'The update failed: see above.')), 'pause', 'exit /b 1'
    $cmd = Join-Path $home_ 'panel-update.cmd'
    [IO.File]::WriteAllText($cmd, (($lines -join [Environment]::NewLine) + [Environment]::NewLine), (New-Object Text.UTF8Encoding $false))
    $script:updating = Start-Process cmd.exe -ArgumentList '/c', ('"' + $cmd + '"') -WorkingDirectory $root -PassThru
    $script:newer = $null
    State
}
function State {
    if ($script:ask -and $script:ask.State -ne 'Running') {
        $script:newer = @(Receive-Job $script:ask -ErrorAction SilentlyContinue)[-1]
        Remove-Job $script:ask -Force
        $script:ask = $null
    }
    if ($script:askRel -and $script:askRel.State -ne 'Running') {
        $script:rel = @(Receive-Job $script:askRel -ErrorAction SilentlyContinue | Where-Object { $_ -is [hashtable] })[-1]
        Remove-Job $script:askRel -Force
        $script:askRel = $null
    }
    if ($script:askLarp -and $script:askLarp.State -ne 'Running') {
        $lres = @(Receive-Job $script:askLarp -ErrorAction SilentlyContinue | Where-Object { $_ -is [hashtable] })[-1]
        Remove-Job $script:askLarp -Force
        $script:askLarp = $null
        $script:larpFetching = $false
        if ($lres -and $lres.ok -and @($lres.releases).Count -gt 0) {
            $script:larpOffline = $false
            $script:larpReleases = @($lres.releases | ForEach-Object { @{ tag = [string]$_.tag; date = [string]$_.date; prerelease = [bool]$_.prerelease } })
            if (-not $Shot) {
                try { ConvertTo-Json -InputObject @($script:larpReleases) | Set-Content -LiteralPath $script:larpCacheFile -Encoding UTF8 } catch { }
            }
        } else {
            $script:larpOffline = $true
        }
        Update-LarpLatest
        Refresh-LarpVersions
        Update
    }
    if ($script:rel) {
        $cleanNote = if ($script:rel.note) { ($script:rel.note -replace '^(Changes|What''s new|Novidades):\s*', '').Trim() } else { '' }
        $shortNote = if ($cleanNote.Length -gt 120) { $cleanNote.Substring(0, 117).TrimEnd() + '...' } else { $cleanNote }
        $sub = if ($shortNote) { $shortNote } else { T 'Clique para atualizar automaticamente' 'Click to update automatically' }
        Set-UpdateCard (T 'Nova versão' 'New version') $script:rel.tag $sub $cleanNote
    }
    $updating = $script:updating -and -not $script:updating.HasExited
    $larpInstalling = $script:larpInstallProc -and -not $script:larpInstallProc.HasExited
    if ($script:larpInstallProc -and $script:larpInstallProc.HasExited) {
        $script:larpInstallProc = $null
        $script:larpInstalled = @(Get-LarpInstalled $script:larpRoot)
        Refresh-LarpVersions
        Update
    }
    $run = Running
    if ($script:started -and $script:started.HasExited -and -not $run) {
        $script:failed = if ($script:started.ExitCode) { $script:started.ExitCode } else { $null }
        $script:started = $null
        if ($now.engine -eq 'larp') {
            $script:larpInstalled = @(Get-LarpInstalled $script:larpRoot)
            Refresh-LarpVersions
            Update
        }
        if ($win.WindowState -eq 'Minimized') { $win.WindowState = 'Normal'; [void]$win.Activate() }
    }
    $newestLarp = Get-LarpNewestInstalled $script:larpInstalled
    $script:larpNewer = if ($newestLarp -and (Test-LarpUpdateAvailable -InstalledTag $newestLarp.tag -LatestTag $script:larpLatest)) { $script:larpLatest } else { $null }
    if ($script:larpNewer) {
        $cardKey = "$($script:larpNewer)|$($newestLarp.tag)"
        if ($script:larpCardKey -ne $cardKey) {
            $script:larpCardKey = $cardKey
            Set-UpdateCard (T "Larp $($script:larpNewer) disponível" "Larp $($script:larpNewer) available") (T 'Instalar' 'Install') (T "Instalada: $($newestLarp.tag) · Clique para instalar" "Installed: $($newestLarp.tag) · Click to install") $null $ui.UpdLarp
        }
    }
    $script:sdk = Find-Sdk
    $built = Test-Path $runner
    $pr = Get-Problem
    $script:fixAct = if ($pr) { $pr.act }
    $ui.Upd.Visibility = if (($script:newer -or $script:rel) -and -not $run -and -not $script:started) { 'Visible' } else { 'Collapsed' }
    $ui.UpdLarp.Visibility = if ($script:larpNewer -and -not $run -and -not $script:started -and -not $larpInstalling) { 'Visible' } else { 'Collapsed' }
    $ui.Fix.Visibility = if ($pr -and $pr.label -and -not $run -and -not $script:started) { 'Visible' } else { 'Collapsed' }
    if ($pr -and $pr.label) { $ui.Fix.Content = $pr.label }
    $ready = if ($now.engine -eq 'larp') { $true } else { $built }
    $ui.Go.IsEnabled = $ready -and -not $pr.xess -and -not $run -and -not $script:started -and -not $updating -and -not $larpInstalling -and -not (($now.fg -like 'xess*' -or ($now.sr -eq 'xess' -and $now.dlss -ne 'off')) -and $script:xessFetch -and -not $script:xessFetch.HasExited)
    $ui.Go.Content = if ($run -or $script:started) { T 'JOGO ABERTO' 'RUNNING' } elseif ($pr -and $pr.folders) { T 'ACERTAR PASTAS' 'FIX FOLDERS' } else { T 'JOGAR' 'PLAY' }
    $amber = $true
    $ui.Status.Text = if ($script:notice -and (Get-Date) -lt $script:notice.until) { $script:notice.text }
        elseif ($pr) { $pr.text }
        elseif ($script:failed) { T "O jogo fechou (código $($script:failed)). Se ele caiu, abra a aba Pastas e aperte Copiar diagnóstico." "The game closed (code $($script:failed)). If it crashed, open the Folders tab and press Copy diagnostic." }
        elseif ($now.engine -eq 'larp') {
            $amber = $false
            if ($larpInstalling) { T 'Instalando Larp numa janela...' 'Installing Larp in a window...' }
            elseif ($newestLarp) { (T 'Larp instalado: ' 'Larp installed: ') + $newestLarp.tag }
            else { T 'Larp será baixado ao clicar em JOGAR.' 'Larp will be downloaded when you press PLAY.' }
        }
        else { $amber = $false; (T 'Versão de ' 'Built ') + (Get-Item $runner).LastWriteTime.ToString('g') }
    Update-Strip $pr $built
    $ui.Status.Foreground = Brush $(if ($amber) { '#FFB067' } else { '#A89FC0' })
}
function Start-Game {
    if ($now.engine -eq 'larp') {
        Save
        $pr = Get-Problem
        if ($pr -and $pr.folders) { $script:failed = $null; $ui.Tabs.Children[5].IsChecked = $true; State; return }
        $larpArgs = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', ('"' + (Join-Path $PSScriptRoot 'larp.ps1') + '"'), '-Play', '-Version', $script:larpVersion)
        if ($now.console -eq 'series-s') { $larpArgs += '-SeriesS' }
        $script:failed = $null
        $script:started = Start-Process powershell.exe -ArgumentList $larpArgs -WorkingDirectory $root -PassThru
        $win.WindowState = 'Minimized'
        State
        return
    }
    Save
    Write-Controls
    $pr = Get-Problem
    if ($pr -and $pr.folders) { $script:failed = $null; $ui.Tabs.Children[5].IsChecked = $true; State; return }
    if ($pr -and $pr.xess) { State; return }
    $presentMonFile = if ($now.measure) { Find-PresentMon }
    if ($presentMonFile) {
        # The recorder waits for the game by itself. Windows asks for administrator rights first; a refusal is written to measure-status.txt in the folder and the game runs unmeasured (the same as the native launcher).
        # Only administrators can change this folder: the elevated recorder writes nowhere an ordinary account could plant a link (measure.ps1 refuses any other place).
        $folder = Join-Path ([Environment]::GetFolderPath('CommonApplicationData')) ('VIctoryMeasure-' + [string][DateTimeOffset]::UtcNow.ToUnixTimeSeconds() + '-' + $PID)
        $arg = @('-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', ('"' + (Join-Path $PSScriptRoot 'measure.ps1') + '"'), '-OutDir', ('"' + $folder + '"'), '-PresentMonPath', ('"' + $presentMonFile + '"'), '-Settings', ('"' + (Join-Path $home_ 'panel.json') + '"'), '-SinceUnix', [string][DateTimeOffset]::UtcNow.ToUnixTimeSeconds())
        $refusal = Start-Recorder $folder $arg
        if ($refusal) { [void][Windows.MessageBox]::Show($refusal, "Butuca's Build", 'OK', 'Warning') }
    }
    if ($now.lsfg -and $lossless) { Start-Process 'steam://rungameid/993090' }
    $lines = @('@echo off', 'chcp 65001 >nul', 'title Butuca''s Build')
    if ($env:VICTORY_RUNNER) { $lines += 'set "VICTORY_RUNNER=' + $env:VICTORY_RUNNER + '"' }
    foreach ($kv in (Vars).GetEnumerator()) { $lines += 'set "' + $kv.Key + '=' + $kv.Value + '"' }
    if ($now.fg -notlike 'xess*' -and $now.sr -ne 'xess' -and ($now.console -eq 'series-x' -or $prebuilt) -and $now.dlss -ne 'off' -and -not $sdk) {
        $lines += 'powershell -NoProfile -ExecutionPolicy Bypass -File "' + "$root\scripts\get-nvidia-sdks.ps1" + '"'
        $lines += 'set "VICTORY_STREAMLINE_DIR=' + "$root\nvidia-sdk\Streamline\bin\x64" + '"'
    }
    # The game's messages go to a file the player can send; the log window, when asked for, follows that file.
    [void](New-Item -ItemType Directory -Force (Split-Path $script:RunLog))
    $lines += 'set "VICTORY_LOG_FILE=' + $script:RunLog + '"'
    $lines += 'set "VICTORY_LOG_WINDOW=' + $now.log + '"'
    $lines += 'call "' + "$root\Play-VIctory.cmd" + '"'
    $lines += 'exit /b %errorlevel%'
    $script:failed = $null
    $launch = Join-Path $home_ 'panel-launch.cmd'
    [IO.File]::WriteAllText($launch, (($lines -join [Environment]::NewLine) + [Environment]::NewLine), (New-Object Text.UTF8Encoding $false))
    $start = New-Object System.Diagnostics.ProcessStartInfo
    $start.FileName = $env:ComSpec
    $start.Arguments = '/d /c ""' + $launch + '""'
    $start.WorkingDirectory = $root
    $start.UseShellExecute = $false
    $start.CreateNoWindow = $true
    $script:started = [System.Diagnostics.Process]::Start($start)
    $win.WindowState = 'Minimized'
    State
}
$ui.Go.Add_Click({ try { Start-Game } catch { $ui.Status.Text = "$_" } })
$ui.Upd.Add_Click({ try { Start-Update } catch { $ui.Status.Text = "$_" } })
$ui.UpdLarp.Add_Click({ try { if ($script:larpNewer) { Start-LarpInstall $script:larpNewer } } catch { $ui.Status.Text = "$_" } })
$ui.Fix.Add_Click({ try { if ($script:fixAct) { & $script:fixAct }; State } catch { $ui.Status.Text = "$_" } })
$ui.Min.Add_Click({ $win.WindowState = 'Minimized' })
$ui.Close.Add_Click({ $win.Close() })
$win.Add_Closing({ Save })
$ui.Keys.Text = T 'Ctrl+1…6 troca de aba · Ctrl + e − mudam o tamanho · Enter joga · Esc fecha · Ajuda: aba Pastas' 'Ctrl+1…6 switches tab · Ctrl + and − resize · Enter plays · Esc closes · Help: Folders tab'
$win.Add_PreviewKeyDown({ param($s, $e)
    if ($script:capturing) {
        # waiting for the new key of a control: every key goes to it (Esc cancels), not to the window's shortcuts
        $e.Handled = $true
        if ($e.IsRepeat) { return }
        $vk = Key-ToVk $e
        if ($vk -eq 27) { $script:capturing = $null; $script:keyMsg = T 'A tecla não mudou.' 'The key did not change.'; Refresh-Keys }
        elseif (Key-Usable $vk) { Set-Key $script:capturing $vk }
        else { $script:keyMsg = $(if ($vk -in 112, 114) { T 'F1 e F3 abrem o menu e o painel do jogo: escolha outra tecla.' 'F1 and F3 open the game''s menu and panel: pick another key.' } else { T 'O jogo não lê essa tecla: escolha outra.' 'The game does not read that key: pick another.' }); Refresh-Keys }
        return
    }
    if (-not ([Windows.Input.Keyboard]::Modifiers -band [Windows.Input.ModifierKeys]::Control)) { return }
    $k = "$($e.Key)"
    if ($k -match '^(D|NumPad)([1-6])$') { $ui.Tabs.Children[[int]$Matches[2] - 1].IsChecked = $true; $e.Handled = $true; return }
    $z = if ($now._zoom) { $now._zoom } else { $autoZoom }
    if ($k -in 'OemPlus', 'Add') { $now._zoom = [math]::Min(2.5, $z + 0.25) } elseif ($k -in 'OemMinus', 'Subtract') { $now._zoom = [math]::Max(1, $z - 0.25) } elseif ($k -in 'D0', 'NumPad0') { $now.Remove('_zoom') } else { return }
    Fit; $e.Handled = $true
})
$clock = New-Object Windows.Threading.DispatcherTimer
$clock.Interval = [TimeSpan]::FromSeconds(2)
$clock.Add_Tick({ State })
$clock.Start()
Update
State
if ($Shot) {
    # The window's own picture (not the screen): drawn off to the side, then rendered at -Scale times 96 dpi, the way a 200 % screen would.
    $win.ShowInTaskbar = $false; $win.WindowStartupLocation = 'Manual'; $win.Left = -30000; $win.Top = 0; $win.ShowActivated = $false
    $win.Add_ContentRendered({
        [void]$win.Dispatcher.BeginInvoke([Windows.Threading.DispatcherPriority]::ApplicationIdle, [Action]{
            if ($Scroll) { $ui.Scroll.ScrollToVerticalOffset($Scroll); $ui.Scroll.UpdateLayout() }
            $el = $win.Content
            $bmp = [Windows.Media.Imaging.RenderTargetBitmap]::new([int]($el.ActualWidth * $Scale), [int]($el.ActualHeight * $Scale), 96 * $Scale, 96 * $Scale, [Windows.Media.PixelFormats]::Pbgra32)
            $bmp.Render($el)
            $enc = New-Object Windows.Media.Imaging.PngBitmapEncoder
            $enc.Frames.Add([Windows.Media.Imaging.BitmapFrame]::Create($bmp))
            $fs = [IO.File]::Create($Shot); $enc.Save($fs); $fs.Close()
            $win.Close()
        })
    })
}
[void]$win.ShowDialog()
