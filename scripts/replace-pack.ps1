# The replacement programs a build packs into the program (crates\victory-gpu\build.rs, VICTORY_REPLACE_PACK_DIR): the
# variable (or local.cmd's, where folders.ps1 is loaded) when it is set, else shaders-replace\out beside the data folder
# when that is there. Dot-source it, then call it before `cargo build`; it returns what to say about the build.
function Set-ReplacePack([string]$data) {
    if (-not $env:VICTORY_REPLACE_PACK_DIR -and (Get-Command Local-Get -ErrorAction SilentlyContinue)) {
        $env:VICTORY_REPLACE_PACK_DIR = Local-Get 'VICTORY_REPLACE_PACK_DIR'
    }
    if (-not $env:VICTORY_REPLACE_PACK_DIR) {
        if (-not $data) { $data = $env:VICTORY_DATA_DIR }
        if (-not $data) { $data = 'D:\VIctory-data\data' }
        # (.NET's path calls: Join-Path fails on a drive this PC does not have)
        $beside = [IO.Path]::GetDirectoryName($data.TrimEnd('\'))
        if ($beside) {
            $dir = [IO.Path]::Combine($beside, 'shaders-replace', 'out')
            if (Test-Path -LiteralPath $dir -PathType Container) { $env:VICTORY_REPLACE_PACK_DIR = $dir }
        }
    }
    if ($env:VICTORY_REPLACE_PACK_DIR) {
        # Cargo sees a changed file by its time alone, and a set copied back keeps its old ones: the content decides too.
        $all = @(Get-ChildItem -LiteralPath $env:VICTORY_REPLACE_PACK_DIR -Recurse -File -ErrorAction SilentlyContinue | Sort-Object FullName |
            ForEach-Object { $_.FullName + ' ' + (Get-FileHash -LiteralPath $_.FullName).Hash }) -join ';'
        $sha = [Security.Cryptography.SHA256]::Create()
        $env:VICTORY_REPLACE_PACK_STAMP = [BitConverter]::ToString($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($all))).Replace('-', '').Substring(0, 16)
        return "Replacement programs packed from $env:VICTORY_REPLACE_PACK_DIR"
    }
    $env:VICTORY_REPLACE_PACK_STAMP = $null
    return 'This build has NO replacement programs (no VICTORY_REPLACE_PACK_DIR): host ray tracing uses the programs the preload translates (VICTORY_RT_AUTO).'
}
