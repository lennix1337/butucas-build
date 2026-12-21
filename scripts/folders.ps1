# Shared by setup.ps1 and panel.ps1: the player's folders (local.cmd), their checks in plain words, and the text a helper needs.
# Dot-sourced after the caller has set $root and the T function (Portuguese or English by the UI language).
# local.cmd is not in Git. Play-VIctory.cmd calls it, and a line there is "if not defined X set ...", so a variable already set
# in the environment wins over it.
$script:LocalFile = Join-Path $root 'local.cmd'
$script:VHome = Join-Path $env:LOCALAPPDATA 'victory'
$script:RunLog = Join-Path $script:VHome 'logs\last-run.log'

function Local-Raw([string]$name) {
    if (Test-Path $script:LocalFile) {
        $m = [regex]::Match([IO.File]::ReadAllText($script:LocalFile), '(?im)set\s+"' + $name + '=([^"]*)"')
        if ($m.Success) { return $m.Groups[1].Value }
    }
    return $null
}
# The value the launcher will use: the environment first, then local.cmd.
function Local-Get([string]$name) {
    $v = [Environment]::GetEnvironmentVariable($name)
    if ($v) { return $v }
    return (Local-Raw $name)
}
function Local-Clear([string]$name) {
    if (Test-Path $script:LocalFile) {
        $keep = @(Get-Content $script:LocalFile | Where-Object { $_ -notmatch ('set\s+"' + $name + '=') })
        [IO.File]::WriteAllLines($script:LocalFile, $keep, (New-Object Text.UTF8Encoding $false))
    }
}
function Local-Set([string]$name, [string]$value) {
    if ($name -notmatch '^[A-Za-z0-9_]+$') { throw "Invalid local.cmd variable name: $name" }
    if ($value -match '["\r\n%]') { throw "Value for $name contains disallowed characters (quote, newline, or percent)." }
    Local-Clear $name
    $keep = @()
    if (Test-Path $script:LocalFile) { $keep = @(Get-Content $script:LocalFile) }
    $keep += ('@if not defined ' + $name + ' set "' + $name + '=' + $value + '"')
    [IO.File]::WriteAllLines($script:LocalFile, $keep, (New-Object Text.UTF8Encoding $false))
}

# What each folder is, in plain words. Kind: game and title have a content check; data and cache only have to be writable.
$script:Folders = @(
    @{ key = 'VICTORY_GAME_DIR'; kind = 'game'; label = (T 'Pasta do jogo' 'Game folder')
       what = (T 'A pasta da SUA cópia do jogo, a que tem o executável dele.' 'The folder of YOUR own copy of the game, the one with its executable.') }
    @{ key = 'VICTORY_TITLE_DIR'; kind = 'title'; label = (T 'Dados de compatibilidade (opcional)' 'Compatibility data (optional)')
       what = (T 'Os dados padrão já estão incorporados. Uma pasta local com ambos os arquivos pode substituí-los.' 'Default data is embedded. A local folder containing both files may override it.') }
    @{ key = 'VICTORY_DATA_DIR'; kind = 'data'; label = (T 'Pasta de dados' 'Data folder')
       what = (T 'Onde ficam os seus saves e os dados do jogo.' 'Where your saves and the game''s data go.') }
    @{ key = 'VICTORY_CACHE_DIR'; kind = 'cache'; label = (T 'Pasta de cache' 'Cache folder')
       what = (T 'Arquivos temporários dos shaders. Pode ocupar vários GB e pode ser apagada: o jogo refaz.' 'Temporary shader files. They can take several GB and can be deleted: the game makes them again.') }
)

function Game-There([string]$d) { [bool]($d -and ((Test-Path -LiteralPath "$d\game_scarlett_master.exe") -or (Test-Path -LiteralPath "$d\gta6.exe"))) }
function Title-There([string]$d) {
    [bool]($d -and (Test-Path -LiteralPath (Join-Path $d 'title.toml') -PathType Leaf) -and (Test-Path -LiteralPath (Join-Path $d 'bcpack-tables.bin') -PathType Leaf))
}

# Where a folder points when nothing is set. A release package keeps data and cache under the player's profile; a
# source checkout keeps the launcher's own default (Play-VIctory.cmd).
function Folder-Default([hashtable]$f) {
    $prebuilt = Test-Path (Join-Path $root 'target\release\PREBUILT')
    switch ($f.kind) {
        'title' {
            $d = Local-Get 'VICTORY_DATA_DIR'; if (-not $d) { $d = if ($prebuilt) { Join-Path $script:VHome 'data' } else { 'D:\VIctory-data\data' } }
            $default = Join-Path $d 'title'
            $game = Local-Get 'VICTORY_GAME_DIR'
            foreach ($candidate in @($default; if ($game) { Join-Path $game 'title'; $game })) {
                if (Title-There $candidate) { return $candidate }
            }
            return $default
        }
        'data'  { return $(if ($prebuilt) { Join-Path $script:VHome 'data' } else { 'D:\VIctory-data\data' }) }
        'cache' { return $(if ($prebuilt) { Join-Path $script:VHome 'cache' } else { 'D:\VIctory-data\cache-pareto' }) }
        default { return $null }
    }
}
# The folder in use: what is set, else the default.
function Folder-Value([hashtable]$f) {
    $v = Local-Get $f.key
    if ($v) { return $v }
    return (Folder-Default $f)
}
# Looks at a folder: ok or not, and one sentence of what to do.
function Folder-Check([hashtable]$f, [string]$path) {
    if ($f.kind -eq 'title' -and -not (Title-There $path)) { return @{ ok = $true; msg = (T 'Dados padrão incorporados.' 'Default data embedded.') } }
    if (-not $path) { return @{ ok = $false; msg = (T 'Não definida. Aperte Trocar e escolha a pasta.' 'Not set. Press Change and pick the folder.') } }
    if (-not (Test-Path -LiteralPath $path -PathType Container)) {
        if ($f.kind -in 'data', 'cache') { return @{ ok = $true; msg = (T 'Ainda não existe; o launcher cria quando precisar.' 'Does not exist yet; the launcher makes it when needed.') } }
        return @{ ok = $false; msg = (T 'Esta pasta não existe (foi movida ou apagada?). Aperte Trocar.' 'This folder does not exist (moved or deleted?). Press Change.') } }
    switch ($f.kind) {
        'game' {
            if (-not (Game-There $path)) { return @{ ok = $false; msg = (T 'Não achei o executável do jogo nesta pasta. Escolha a pasta onde ele está.' 'The game''s executable is not in this folder. Pick the folder where it is.') } }
        }
        'title' {
            $miss = @('title.toml', 'bcpack-tables.bin' | Where-Object { -not (Test-Path -LiteralPath (Join-Path $path $_) -PathType Leaf) })
            if ($miss) { return @{ ok = $false; msg = ((T 'Faltam nesta pasta: ' 'Missing in this folder: ') + ($miss -join ', ') + (T '. O projeto não fornece esses arquivos.' '. This project does not provide these files.')) } }
        }
    }
    $free = ''
    try { $d = [IO.DriveInfo]::new([IO.Path]::GetPathRoot($path)); $free = ' ' + (T ('(' + [math]::Round($d.AvailableFreeSpace / 1GB) + ' GB livres)') ('(' + [math]::Round($d.AvailableFreeSpace / 1GB) + ' GB free)')) } catch { }
    return @{ ok = $true; msg = ((T 'Tudo certo.' 'All good.') + $free) }
}
# Asks Windows for a folder.
function Pick-Folder([string]$what, [string]$start) {
    Add-Type -AssemblyName System.Windows.Forms
    $d = New-Object Windows.Forms.FolderBrowserDialog
    $d.Description = $what
    if ($start -and (Test-Path -LiteralPath $start -PathType Container)) { $d.SelectedPath = $start }
    if ($d.ShowDialog() -eq 'OK') { return $d.SelectedPath }
    return $null
}

# A path with the user's name taken out, for text that goes to another person.
function Mask([string]$s) {
    if (-not $s) { return $s }
    if ($env:USERPROFILE) {
        # Match the entire profile path, including escaped separators and case differences.
        $parts = [regex]::Split($env:USERPROFILE.TrimEnd([char[]]@('\', '/')), '[\\/]+')
        $pattern = (($parts | ForEach-Object { [regex]::Escape($_) }) -join '[\\/]+') + '(?=$|[\\/\s"''<>|,;:)\]])'
        $s = [regex]::Replace($s, $pattern, '%USERPROFILE%', 'IgnoreCase')
    }
    if ($env:USERNAME.Length -ge 3) { $s = [regex]::Replace($s, [regex]::Escape($env:USERNAME), '<usuario>', 'IgnoreCase') }
    if ($env:COMPUTERNAME) { $s = [regex]::Replace($s, [regex]::Escape($env:COMPUTERNAME), '<pc>', 'IgnoreCase') }
    $s
}
# The text a helper (a person or an assistant) needs. No personal paths; $extra: lines the caller adds (the panel's choices).
# The features on by default that need keys the title folder's title.toml lacks (scripts\title-facts.txt, shared with the layer's
# own start-up check). Returns @{ name; keys } per feature; empty when the folder is fine or not readable yet (the folder
# check says that). A switch VAR=value is met when VAR is unset in this process or equal.
function Get-FactsGap {
    $tf = Join-Path $PSScriptRoot 'title-facts.txt'
    $folder = $script:Folders | Where-Object { $_.kind -eq 'title' } | Select-Object -First 1
    $toml = if ($folder) { Join-Path (Folder-Value $folder) 'title.toml' }
    if (-not $folder -or -not (Title-There (Folder-Value $folder))) { $toml = Join-Path $root 'title.toml' }
    if (-not (Test-Path -LiteralPath $tf) -or -not $toml -or -not (Test-Path -LiteralPath $toml)) { return @() }
    $have = @{}
    foreach ($l in [IO.File]::ReadLines($toml)) { if ($l -match '^\s*"?([A-Za-z0-9_.]+)"?\s*=') { $have[$Matches[1]] = $true } }
    foreach ($l in [IO.File]::ReadLines($tf)) {
        if ($l.StartsWith('#') -or -not $l.Trim()) { continue }
        $f = $l -split '\|'
        if ($f.Count -lt 6) { continue }
        if ($f[1] -ne '-') {
            $var, $val = $f[1] -split '=', 2
            $cur = [Environment]::GetEnvironmentVariable($var)
            if ($cur -and $cur -ne $val) { continue }
        }
        $miss = @($f[2] -split '\s+' | Where-Object { $_ -and -not $have.ContainsKey($_) })
        if ($miss) { @{ name = $(if ($pt) { $f[3] } else { $f[4] }); keys = $miss } }
    }
}

function Get-Diagnostic([string[]]$extra = @()) {
    $o = New-Object Collections.Generic.List[string]
    $pre = Join-Path $root 'target\release\PREBUILT'
    $rel = if (Test-Path $pre) { (Get-Content $pre) -join ' ' } else { 'source checkout' }
    $os = Get-CimInstance Win32_OperatingSystem -ErrorAction SilentlyContinue
    $o.Add("Butuca's Build - diagnostic")
    $o.Add("release: $rel")
    $o.Add("windows: $($os.Caption) $($os.Version)")
    foreach ($cpu in @(Get-CimInstance Win32_Processor -ErrorAction SilentlyContinue)) {
        $o.Add("cpu: $($cpu.Name), $($cpu.NumberOfLogicalProcessors) logical processors")
    }
    if ($os.TotalVisibleMemorySize) {
        $o.Add("ram: $([math]::Round($os.TotalVisibleMemorySize / 1MB, 2)) GiB visible")
    }
    foreach ($g in @(Get-CimInstance Win32_VideoController -ErrorAction SilentlyContinue | Where-Object { $_.PNPDeviceID -like 'PCI*' })) {
        $v = "$($g.DriverVersion)"
        if ($g.Name -like 'NVIDIA*' -and $v -match '(\d)\.(\d{4})$') { $n = $Matches[1] + $Matches[2]; $v = "$v (NVIDIA " + $n.Substring(0, 3) + '.' + $n.Substring(3) + ')' }
        $o.Add("gpu: $($g.Name), driver $v, $(([datetime]$g.DriverDate).ToString('yyyy-MM-dd'))")
    }
    foreach ($f in $script:Folders) {
        $set = [bool](Local-Get $f.key)
        $val = Folder-Value $f
        $c = Folder-Check $f $val
        $o.Add("$($f.key): set=$(if ($set) { 'yes' } else { 'no (default)' }) valid=$(if ($c.ok) { 'yes' } else { 'NO' }) path=$(Mask $val)")
    }
    $o.Add("program: victory.exe present=" + $(if (Test-Path (Join-Path $root 'target\release\victory.exe')) { 'yes' } else { 'NO' }) + ", nvidia files present=" + $(if (Test-Path (Join-Path $root 'nvidia-sdk\Streamline\bin\x64\sl.dlss.dll')) { 'yes' } else { 'no' }))
    $gap = @(Get-FactsGap)
    $o.Add("compatibility keys absent from selected title.toml (internal diagnostic, not player settings): " + $(if ($gap) { ($gap | ForEach-Object { $_.keys -join ' ' }) -join ' ' } else { 'none' }))
    foreach ($l in $extra) { $o.Add($l) }
    if (Test-Path $script:RunLog) {
        $hit = @(Select-String -Path $script:RunLog -Pattern '\b(WARN|ERROR|PANIC)\b|panicked' -ErrorAction SilentlyContinue | ForEach-Object { $_.Line })
        $o.Add("last run log: $(Mask $script:RunLog) ($((Get-Item $script:RunLog).LastWriteTime.ToString('yyyy-MM-dd HH:mm'))), $($hit.Count) WARN/ERROR lines, last 25:")
        foreach ($l in ($hit | Select-Object -Last 25)) { $o.Add('  ' + (Mask ($(if ($l.Length -gt 220) { $l.Substring(0, 220) + '...' } else { $l })))) }
    } else { $o.Add('last run log: none yet (it is made when the game is started from the panel)') }
    ($o -join [Environment]::NewLine)
}
