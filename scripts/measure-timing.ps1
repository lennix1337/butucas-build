# Timing of a recording that starts after the game did. The launcher starts the recorder and the game without
# waiting for Windows' administrator question, so the game may open first (the recorder still accepts it: it was
# created after the request, see -SinceUnix in measure.ps1). The first rows of the CSV are then not the game's first
# second, and the seconds to leave out as "not gameplay" are counted from the game's start, not from the first row.
# Dot-source this file.

# How long after the game's start the recording began, in seconds, never negative.
function Get-LateSeconds([datetime]$gameStartedUtc, [datetime]$recordingStartedUtc) {
    [math]::Max(0.0, ($recordingStartedUtc.ToUniversalTime() - $gameStartedUtc.ToUniversalTime()).TotalSeconds)
}

# Seconds of the CSV to skip so that the gameplay figures leave out the first $skipSeconds of the game's life.
function Get-EffectiveSkip([int]$skipSeconds, [double]$lateSeconds) {
    [int][math]::Max(0, [math]::Ceiling($skipSeconds - $lateSeconds))
}

# The recorder runs elevated, so it writes only into a folder that administrators alone control. When it refuses the
# folder it was given, it leaves the reason in that folder's measure-status.txt (the launcher reads it and stops saying
# "asking") only if the folder exists and passes $isSafe, which returns $null or the reason it is not safe. A folder an
# ordinary user could have prepared gets nothing: writing there is what the refusal is about.
function Write-RefusalNote([string]$folder, [string]$reason, [scriptblock]$isSafe = { param($f) Test-AdminOwned $f }) {
    if (-not (Test-Path -LiteralPath $folder -PathType Container)) { return }
    if (& $isSafe $folder) { return }
    "$(Get-Date -Format o) FAILED: $reason" | Add-Content -LiteralPath (Join-Path $folder 'measure-status.txt')
}
