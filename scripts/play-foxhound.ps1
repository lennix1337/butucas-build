# Starts your own copy of the title on foxhound with the settings tested on an RTX 4070 SUPER (Series X profile,
# 2560x1440 output, DLSS Quality when NVIDIA Streamline is set up).
#
#   .\scripts\play-foxhound.ps1 -Exe 'D:\MyDump\<the title executable>'
#   .\scripts\play-foxhound.ps1 -Exe ... -Dlss off            the title's own upscaling, no DLSS
#   .\scripts\play-foxhound.ps1 -Exe ... -Dlss balanced -FrameGen
#   .\scripts\play-foxhound.ps1 -Exe ... -SeriesS             Series S profile (1280x720 inside, faster, softer)
#   .\scripts\play-foxhound.ps1 -Exe ... -Build diag          diagnostics build (slower; captures, timelines)
#   .\scripts\play-foxhound.ps1 -Exe ... -Res wide            5120x1440 (32:9): the scene and the title's camera made for it, the interface kept 16:9 in the middle
#   .\scripts\play-foxhound.ps1 -Exe ... -More @{VICTORY_AMBIENT_SPECULAR='0'}   add or override switches
#
# In the game, F1 opens a settings menu (arrow keys pick and change, Enter does it). What it saves goes to
# victory-settings.txt in the repository's folder and is applied here at every start, over the options above;
# delete that file to go back to them.
#
# Build first (README). Run from a normal window, not as administrator. Each run writes a log to
# %LOCALAPPDATA%\victory\logs. Every VICTORY_... switch is described in a comment where the code reads it.
param(
    [Parameter(Mandatory)][string]$Exe,
    [ValidateSet('diag', 'release')][string]$Build = 'release',
    [switch]$SeriesS,
    # 1440: output and scene 2560x1440 (Series X, the image is patched); 1080to1440: scene 1920x1080 upscaled by
    # the title; 4k: the stock Series X output (3840x2160); wide: output and scene 5120x1440 (VICTORY_DISPLAY_WIDE;
    # Series X only, the image is patched, never run on the title before this was added); another wide size:
    # -Res 1440 -More @{VICTORY_DISPLAY_WIDE='3440x1440'}
    [ValidateSet('1440', '1080to1440', '4k', 'wide')][string]$Res = '1440',
    # DLSS Super Resolution in place of the title's upscaling; needs NVIDIA Streamline (README).
    [ValidateSet('off', 'dlaa', 'quality', 'balanced', 'performance')][string]$Dlss = 'quality',
    # DLSS Frame Generation (RTX 40 or later, hardware-accelerated GPU scheduling on); needs DLSS.
    [switch]$FrameGen,
    # Frames shown for each one rendered with -FrameGen: 2 to 6 (more than 2 needs an RTX 50; the layer asks the
    # driver how many this card does and gives no more).
    [ValidateRange(2, 6)][int]$FrameGenX = 2,
    # Frame generation is made ready at every start with Streamline, on or off, so that the F1 menu switches it
    # and changes its amount while playing. -NoFrameGenReady: only with -FrameGen, as before.
    [switch]$NoFrameGenReady,
    # Frames begin every 1/Fps s whatever the title asks (it asks 1/30). 1000, the default: no cap, a frame
    # begins as soon as the last is done. 30: the title's own rate.
    [ValidateRange(1, 1000)][int]$Fps = 1000,
    # The streaming and submitting-thread switches (each described where the code reads it), all on at once.
    # Newer than the settings above and not yet measured in the world one by one; -More turns any of them off.
    [switch]$Fast,
    [hashtable]$More = @{}
)
$repo = Split-Path $PSScriptRoot -Parent
# What the F1 menu saved: its own choices (VICTORY_MENU_...) stand in for this script's options, and its
# switches go over the settings below. An empty value unsets a switch.
$menuFile = Join-Path $repo 'victory-settings.txt'
$menu = [ordered]@{}
if (Test-Path -LiteralPath $menuFile) {
    foreach ($line in Get-Content -LiteralPath $menuFile) {
        if ($line -match '^\s*(VICTORY_[A-Z0-9_]+)\s*=(.*)$') { $menu[$Matches[1]] = $Matches[2].Trim() }
    }
}
$fpsWanted = $Fps
if ($menu.Contains('VICTORY_MENU_CONSOLE')) { $SeriesS = $menu['VICTORY_MENU_CONSOLE'] -eq 'series-s' }
if ($menu['VICTORY_MENU_RES'] -in '1440', '1080to1440', '4k', 'wide') { $Res = $menu['VICTORY_MENU_RES'] }
if ($menu['VICTORY_MENU_DLSS'] -in 'off', 'dlaa', 'quality', 'balanced', 'performance') { $Dlss = $menu['VICTORY_MENU_DLSS'] }
$timesWanted = $FrameGenX
if ($menu.Contains('VICTORY_MENU_FRAMEGEN')) {
    # 0: off; 2 to 6: that many frames shown for each one rendered (1, from an older file: 2).
    $FrameGen = $menu['VICTORY_MENU_FRAMEGEN'] -match '^[1-6]$'
    if ($menu['VICTORY_MENU_FRAMEGEN'] -match '^[2-6]$') { $timesWanted = [int]$menu['VICTORY_MENU_FRAMEGEN'] }
}
if ($menu['VICTORY_MENU_FPS'] -match '^\d+$' -and [int]$menu['VICTORY_MENU_FPS'] -ge 1 -and [int]$menu['VICTORY_MENU_FPS'] -le 1000) { $fpsWanted = [int]$menu['VICTORY_MENU_FPS'] }
$settings = @{
    # Submission and copy machinery
    VICTORY_THIN = '1'; VICTORY_JOIN_PARTS = '16'; VICTORY_RELAY = '2'; VICTORY_RELAY_COPY = '1'; VICTORY_WIDE_BACK = '1'
    VICTORY_CARD_REHASH_RUNS = '1'; VICTORY_JOIN_COPIES = '1'; VICTORY_CARD_STEPS = '2'; VICTORY_CARD_AWAKE = '1'
    VICTORY_CARD_BUFFERS_MIN_KB = '64'; VICTORY_INDIRECT_WINDOW = '1'; VICTORY_INDIRECT_BATCH = '2'
    VICTORY_UPLOAD_AHEAD = '1'; VICTORY_SHOW_AFTER = '1'; VICTORY_MAP_THREADS = '1'
    # The cuts of 29/11 (docs/findings.md "FPS at dusk, 29/11"), each with its run
    # no keep-awake dispatches on the card while it works (-2.5, -2.8, -1.8 ms p50 in three dusk runs: s10, cw0, cw1)
    VICTORY_AWAKE_REST = '1'
    # a declared write covers the 64 KiB pieces the compares ever saw change (COMPARE_HOT keeps that history)
    VICTORY_COMPARE_HOT = '1'
    VICTORY_DECLARE_LEARNED = '1'
    # the steps' fills go to the card as one table and a dispatch (-0.28 ms, p90 -0.7: gp1)
    VICTORY_FILL_BATCH = '1'
    VICTORY_BAR_POOL = '1'
    # a waterfall loop proven once stays proven in a program's other forms (decal pass 148 -> 40 group barriers)
    VICTORY_WATERFALL_FORMS = '1'
    # the send thread records our own lists (-1.2 ms p50, -4.0 ms of the submitting thread: m4)
    VICTORY_RECORD_BEHIND = '1'
    # and the list that sends changed bytes to the card (-1.1 ms p50 with the one before: m4)
    VICTORY_SENDS_BEHIND = '1'
    VICTORY_CARD_BEHIND = '1'
    VICTORY_SECTION_MB = '16'
    # list threads: what a list holds is looked up once (-12 to -21 ms of their CPU a frame, -1.0 to -1.5 ms p50: s2, v1)
    VICTORY_LIST_HOLDS = '1'
    # a table entry is read once (-8 ms of CPU a frame, -0.9 ms p50: v1)
    VICTORY_TABLE_ENTRY_ONCE = '1'
    # a table named before is not named again (-7 ms of CPU a frame, -0.6 ms p50: v1)
    VICTORY_TABLE_NAMED = '1'
    # views that are ready are not asked again (-4 ms of CPU a frame)
    VICTORY_READY_VIEWS = '1'
    # small gains of CPU, on because they are gains: m2, m3, m4
    VICTORY_SRV_FAST = '1'
    VICTORY_CBV_FAST = '1'
    VICTORY_SUBMIT_SCRATCH = '1'
    VICTORY_EXACT_SWEEP_RARE = '1'
    VICTORY_WIDE_WAKE_SLEEPERS = '1'
    # threads remember the window that answered an ask (-0.6 ms p50, -3.0 ms of the list threads: a2)
    VICTORY_BUFFER_COPY_FAST = '1'
    # window asks look with the lock shared first (-1.1 ms of the list threads: a2)
    VICTORY_LOOSE_READ_FIRST = '1'
    # tables read by many threads are locked a shard each (-2.0 ms of CPU a frame: a2)
    VICTORY_LOCK_SHARDS = '1'
    # protection calls joined over runs of blocks, clean refreshes remembered (-0.14 and -0.11 ms p50 over six runs, d2-d8)
    VICTORY_OPEN_RUNS = '1'
    VICTORY_REFRESH_MEMO = '1'
    # the submitting thread: fronts joined flat (-0.59 ms of it), the under-flight compare spread (-0.59), the cheap clean test (-0.52): a3, a4
    VICTORY_JOIN_FLAT = '1'
    VICTORY_UNDER_SPREAD = '1'
    VICTORY_CLEAN_FAST = '1'
    # retired in batches, copies claimed without a park (-7 and -4 ms of CPU a frame, -0.5 and -0.9 ms p50: a4, a5)
    VICTORY_RETIRE_BATCH = '1'
    VICTORY_CLAIM_PARK = '1'
    # smaller gains of the same runs, on because they are gains
    VICTORY_STALE_FROM_SPANS = '1'
    VICTORY_STEPS_SPLIT_REFRESH = '1'
    VICTORY_CARD_WORK_SIDE = '1'
    VICTORY_REMAP_LAND_LATER = '1'
    VICTORY_ASK_STANDS_FIRST = '1'
    VICTORY_TARGET_NO_MAPPING = '1'
    # mesh pipelines given as pieces are made from the book's own containers (11,700 were refused)
    VICTORY_PIECES_MESH = '1'
    # windows and scratch in the card's memory over the bus: 3.1 GB less of the PC's memory and no paging (b1, b2)
    VICTORY_WINDOWS_BAR_MB = '4096'
    VICTORY_SCRATCH_BAR_MB = '1024'
    # 512 idle host lists and not 128: lists given back past 128 were made again, each new buffer waited for (wide1b)
    VICTORY_IDLE_LISTS_WIDE = '1'
    # MakeResident synchronous wait off: avoids 906 ms freezes on new card memory (freeze-prof-1128, 28/11)
    VICTORY_WAIT_RESIDENT = '0'
    # 512 MB of spare scratch chunks and not 128: past it they were made again, each waited for (abspare, spare1)
    VICTORY_SPARE_CHUNKS_WIDE = '1'
    # List upload buffers used again: 19,976 of 20,000 from the pool, mapped-memory waits 9.7 to 1.0 s (pool2)
    VICTORY_UPLOAD_POOL = '1'
    # Read-back buffers used again, not one made per copy back: median -0.10 and -0.20 ms in two in-run A/Bs (abrback, abuav)
    VICTORY_READBACK_POOL = '1'
    # Small gains that kept their sign in two in-run A/Bs (abnight1, abfast)
    VICTORY_POOL_CRITICAL_KEEP = '1'
    VICTORY_HOST_READ_WAIT = '1'
    # Six list threads, not eight: thin6 29.8 and allon 29.2 ms against thin8 30.5 and cs0 30.0 at the same AT
    VICTORY_THIN_THREADS = '6'
    # Descriptors looked at again at the submission: 0 frames with meshes missing against 10 (vf3, pt0)
    VICTORY_THIN_VERIFY = '1'
    # Lists summed at their close: median -0.60 and -0.70 ms, p90 +0.10 and +0.60 ms (lsum60, lsum60b)
    VICTORY_LIST_SUMMARY = '1'
    # Faulting title stores done beside the guards: median -0.55 and -0.70 ms, p90 -1.65 and -0.70 ms (abwideB, abwin)
    VICTORY_STORE_BESIDE = '1'
    # Console-layout fixes and load and flicker fixes of 28/11, on together at the owner's request (allonb-1128-1201: p50 30.1, p95 42.7 ms, warm, no crash); not A/B-ed one by one
    VICTORY_RECT_GS_WRITTEN = '1'
    VICTORY_DERIVED_PIPELINES = '1'
    VICTORY_LOG_ASYNC = '1'
    VICTORY_RTV_STRIDE_112 = '1'
    VICTORY_HEAP_PASS_WARM = '1'
    VICTORY_TEXTURE_FIRST_UPLOAD = '1'
    VICTORY_FLIP_REQUEUE = '1'
    VICTORY_KEEP_SHOWN = '3'
    VICTORY_FLIP_CHANGED_REQUEUE = '1'
    # ray-tracing resolve and activation run without the builder (mirror showed the sky); not run in the game yet
    VICTORY_REFLECT_FIX = '1'
    # graphics pieces get the heap pointers (789 of 931 untranslated shaders had no heap base); not run in the game yet
    VICTORY_PIECES_GRAPHICS_FIX = '1'
    # s_pack_*_b16 and the fixed-position pixel input translated (fix-pixel-xlate); not run in the game yet
    VICTORY_SHADER_PACK16 = '1'
    # an address of two computed terms translated (315 vertex shaders in base-a); not run in the game yet
    VICTORY_SHADER_ADDR2 = '1'
    # translation gaps of the error ledger
    VICTORY_SHADER_RAW_GRAPHICS = '1'
    VICTORY_PIECES_HEAP_PAIR = '1'
    VICTORY_SHADER_BFM64 = '1'
    VICTORY_SHADER_MASK_SELECT = '1'
    VICTORY_SHADER_PS_MIXED_INTERP = '1'
    VICTORY_SHADER_FETCH_FORMATS = '1'
    VICTORY_PIECES_FP16_HALF = '1'
    # the first send's memory made ahead (1 GiB) and its pages copied in pieces; the dynamic descriptor ring bigger, waited for
    VICTORY_FIRST_SEND_AHEAD = '1'
    VICTORY_FIRST_SEND_MB = '1024'
    VICTORY_PRETAKE_PIECES = '1'
    VICTORY_DYNAMIC_SLOTS = '524288'
    VICTORY_DYNAMIC_WAIT = '1'
    # full-screen rectangle passes get the screen budget and workers (cold-cache drops of has-host); not run in the game yet
    VICTORY_SCREEN_RECTS = '1'
    # the in-scatter image is clamped before the raymarch reconstruct (DoubleGhosty port, dg-ambient); not run in the game yet
    VICTORY_AMBIENT_MARCH = '1'
    # the ambient stand-in eases in over this many ms after a cut (dg-ambient); not run in the game yet
    VICTORY_AMBIENT_SETTLE = '250'
    # a compute draw waits its budget for its pipeline instead of being dropped (dg-pipelines); not run in the game yet
    VICTORY_PIPELINE_COMPUTE_WAIT = '1'
    # one-time scene producers get a shared deadline to preserve their lighting tables
    VICTORY_SCENE_PIPELINE_WAIT = '1'
    # a refused pipeline is retried in a simpler form (dg-pipelines; the review said Wine/Proton mostly); not run in the game yet
    VICTORY_PIPELINE_RESCUE = '1'
    # wave64 scalar branches on a mask taken wave-wide, with per-lane retry (dg-shader); not run in the game yet
    VICTORY_SCC_WAVE = '1'
    # wave64 recoveries: far-jump early-out, scalar phis, paired moves (dg-shader); not run in the game yet
    VICTORY_WAVE_RECOVER = '1'
    VICTORY_WAVE_WIDE_LAST = '0'
    # off: foliage and hair vanished with it, and the card took longer (docs/findings.md, 30/11)
    VICTORY_PAIRED_LANES = '0'
    VICTORY_EARLY_SIGNAL = '0'
    VICTORY_LAND_NEWER = '1'
    VICTORY_MARKS = '0'
    VICTORY_PLACED_BEHIND = '1'
    VICTORY_INDEX_HEAP_SPANS = '1'
    VICTORY_PRESENT_BEHIND = '1'
    VICTORY_SUBMIT_HIGH = '1'
    VICTORY_LIST_HIGH = '1'
    VICTORY_STEPS_LEAN = '1'
    VICTORY_JOIN_QUEUES = '1'
    VICTORY_JOIN_LISTS = '96'
    VICTORY_TABLE_LEAN = '1'
    VICTORY_LOD_SCALE = '0.5'
    VICTORY_JOIN_READS = '1'
    # textures of 1 MiB or more looked at again every 60 frames past the schedule (9 were stale for 400 frames); not run in the game yet
    VICTORY_RECHECK_LARGE = '60'
    # pool blocks made ahead by a worker, not on the submitting thread (first world frame); not run in the game yet
    VICTORY_BLOCKS_AHEAD = '2'
    # a pipeline is queued when a list binds it, behind every draw's own request (first world frame); not run in the game yet
    VICTORY_THIN_PIPELINE_AHEAD = '1'
    # never-taken title pages copied while the load screen runs (225 MB in the first world frame); not run in the game yet
    VICTORY_PRETAKE = '1'
    # a freshly committed streaming run is faulted in at once (94,851 page faults in a 332 ms boot freeze); not run in the game yet
    VICTORY_STREAM_PREFAULT = '1'
    # Immediate samplers as a sampler table, so those pipelines are kept in the pipeline library
    # instead of being made again by the driver every run (about half of all pipelines, ~1.4 s each)
    VICTORY_PIPELINE_SAMPLER_TABLE = '1'
    # Shader writes into big write-combined copies stay on the card (-5 ms a frame)
    VICTORY_WC_NO_BACK = '1'; VICTORY_WC_NO_BACK_MIN_KB = '1024'
    # The title's page-mapping copies kept without Windows views (no cutscene freezes at scene cuts)
    VICTORY_SOFT_VIEWS = 'copies'
    # Textures: pool with no blocks made ahead, 16 ms a pass, no catch-up, levels not on demand (sharp)
    VICTORY_TEXTURE_POOL = '1'; VICTORY_RIPE_BLOCKS = '0'; VICTORY_TEXTURE_NO_WAIT = '1'; VICTORY_TEXTURE_CATCHUP = '0'
    VICTORY_TEXTURE_STAGE_MS = '16'; VICTORY_LEVELS_ON_DEMAND = '0'
    VICTORY_PRELUDE_UPLOADS = '1'; VICTORY_SHOW_NEW_LATER = '1'; VICTORY_POOL_SMALL = '0'; VICTORY_TABLED_REREAD = '1'
    VICTORY_QUEUE_HOST_TEXTURES = '0'
    # Descriptor heaps' records
    VICTORY_HEAP_SYNC_FIRST = '1'; VICTORY_SYNC_IN_PLACE = '1'; VICTORY_SPANS_QUICK = '1'; VICTORY_SYNC_FINE = '1'
    VICTORY_HEAP_SYNC_AT_SUBMIT = '1'
    # Light without the title's ray tracing: an estimate of indirect light and of reflections
    VICTORY_AMBIENT = '0.8'; VICTORY_AMBIENT_AIR = '1.5'; VICTORY_AMBIENT_SPECULAR = '1'
    # Pixel programs keep the console's early depth test
    VICTORY_EARLY_DEPTH = '1'
    # Pipelines the title makes are written down, so `victory warm` can make them ahead
    VICTORY_PIPELINE_BOOK = '1'
}
if ($Fast) {
    # Host pipelines: no wait that cannot end in the frame, none while a backlog is queued, extra threads for the
    # slow ones while nothing is asked
    $settings.VICTORY_PIPELINE_WAIT_ONCE = '1'; $settings.VICTORY_PIPELINE_WAIT_BACKLOG = '64'
    $settings.VICTORY_PIPELINE_SLOW_WORKERS = '8'
    # Textures and staging
    $settings.VICTORY_TEXTURE_LOOK_ONCE = '1'; $settings.VICTORY_TEXTURE_READ_AHEAD = '1'; $settings.VICTORY_STAGING_NO_ZERO = '1'
    $settings.VICTORY_SEND_COPIED_FIND = '1'; $settings.VICTORY_FILES_BUFFERED = '1'
    # Title memory by address (the ray-tracing path)
    $settings.VICTORY_MEMORY_FRESH = '1'; $settings.VICTORY_MEMORY_ARENAS_AHEAD = '1'; $settings.VICTORY_MEMORY_QUIET = '1'
    $settings.VICTORY_MEMORY_LAND_SENT = '1'; $settings.VICTORY_MEMORY_ASK_RUNS = '1'; $settings.VICTORY_MEMORY_LEAN = '1'
    $settings.VICTORY_MEMORY_DIRTY = '1'; $settings.VICTORY_MEMORY_BUFFER_FAULTS = '1'
    # The submitting thread
    $settings.VICTORY_REFRESH_PROBE_US = '300'; $settings.VICTORY_DECLARE_ACROSS_LISTS = '1'
    $settings.VICTORY_REFRESH_PROBE_TEXTURES = '1'
    # Graphics pipelines from the title's pieces; a stage that does not translate refuses its pipeline,
    # so the title falls back. Compute from pieces stays off until its layout is right (grey world).
    $settings.VICTORY_PIPELINE_PIECES = '1'; $settings.VICTORY_PIPELINE_PIECES_REFUSE_UNTRANSLATED = '1'
    $settings.VICTORY_PIPELINE_PIECES_ONLY = 'graphics'
    # The submitting thread: refresh sets, refreshes kept across title writes, page parts, sending on its own thread
    $settings.VICTORY_REFRESH_SET = '1'; $settings.VICTORY_TITLE_WRITE_RANGE = '1'
    $settings.VICTORY_UNDER_PARTS = '1'; $settings.VICTORY_SEND_THREAD = '1'
}
# The speed defaults every launcher shares go over the older values above; the options below, the F1 menu and -More
# still win. At another rate than 60 their own pacing is left out (as `victory play` does).
foreach ($line in Get-Content -LiteralPath (Join-Path $repo 'apps\victory\play-defaults.txt')) {
    if ($line -match '^\s*(VICTORY_[A-Z0-9_]+)=(.*)$') { $settings[$Matches[1]] = $Matches[2].Trim() }
}
if ($fpsWanted -ne 60) { $settings.Remove('VICTORY_FRAME_INTERVAL_MS') }
if (-not $SeriesS) {
    if ($Res -eq '1440') { $settings.VICTORY_NATIVE_1440P = '1' }
    elseif ($Res -eq '1080to1440') { $settings.VICTORY_RENDER_1080P = '1' }
    # the runner then also asks for the interface to stay 16:9 in the middle (VICTORY_UI_LETTERBOX)
    elseif ($Res -eq 'wide') { $settings.VICTORY_NATIVE_1440P = '1'; $settings.VICTORY_DISPLAY_WIDE = '5120x1440' }
}
if ($Dlss -ne 'off') {
    # NVIDIA's files: where VICTORY_STREAMLINE_DIR says, else where Get-NVIDIA-DLSS.cmd puts them.
    $sl = if ($env:VICTORY_STREAMLINE_DIR) { $env:VICTORY_STREAMLINE_DIR } else { Join-Path $repo 'nvidia-sdk\Streamline\bin\x64' }
    if (Test-Path (Join-Path $sl 'sl.interposer.dll')) {
        $settings.VICTORY_DLSS = '1'; $settings.VICTORY_DLSS_MODE = $Dlss; $settings.VICTORY_STREAMLINE_DIR = $sl
        if ($FrameGen) { $settings.VICTORY_FRAMEGEN = '1'; $settings.VICTORY_FRAMEGEN_X = [string]$timesWanted }
        elseif (-not $NoFrameGenReady) { $settings.VICTORY_FRAMEGEN = '1'; $settings.VICTORY_FRAMEGEN_X = '0' }   # ready, off
        # Frame generation takes 1.5 to 2 GB of the card's memory, which the layer otherwise fills with textures up
        # to nine tenths of its budget (on a 12 GB card it then ran out: no generated frames). On from the start, it
        # is left a fifth of the budget; ready but off, a little less is held back.
        if ($settings.VICTORY_FRAMEGEN -eq '1') { $settings.VICTORY_TEXTURE_ROOM_PERCENT = if ($FrameGen) { '80' } else { '86' } }
    } else {
        Write-Host "No NVIDIA files in ${sl}: running without DLSS and frame generation. Get-NVIDIA-DLSS.cmd in the"
        Write-Host "repository folder fetches them from NVIDIA once (about 70 MB); VICTORY_STREAMLINE_DIR names another folder."
    }
}
if ($fpsWanted -gt 0) { $settings.VICTORY_FRAME_INTERVAL_US = [string][int][math]::Round(1000000 / $fpsWanted) }
foreach ($k in $menu.Keys) {
    if ($k -like 'VICTORY_MENU_*') { continue }
    if ($menu[$k]) { $settings[$k] = $menu[$k] } else { $settings.Remove($k) }
}
foreach ($k in $More.Keys) { $settings[$k] = $More[$k] }
$console = if ($SeriesS) { 'series-s' } else { 'series-x' }
# For the menu: what it shows as the current choices, where it saves, and how it starts the game again
# (-More is not carried over a restart from the menu).
$settings.VICTORY_MENU_CONSOLE = $console
$settings.VICTORY_MENU_RES = $Res
$settings.VICTORY_MENU_DLSS = if ($settings.VICTORY_DLSS -eq '1') { $Dlss } else { 'off' }
$settings.VICTORY_MENU_FRAMEGEN = if ($settings.VICTORY_FRAMEGEN -eq '1') { [string]$settings.VICTORY_FRAMEGEN_X } else { '0' }
$settings.VICTORY_MENU_FPS = [string]$fpsWanted
$settings.VICTORY_MENU_FILE = $menuFile
$settings.VICTORY_MENU_PLAY = $MyInvocation.MyCommand.Path
$settings.VICTORY_MENU_ARGS = "-Exe '$($Exe -replace "'", "''")' -Build $Build$(if ($NoFrameGenReady) { ' -NoFrameGenReady' })$(if ($Fast) { ' -Fast' })"

$victory = Join-Path $repo "target\$Build\victory.exe"
if (-not (Test-Path $victory)) {
    # Not built yet: built here, once.
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) { Write-Host "No $victory, and no cargo to build it with: install Rust (README), then start this again."; return }
    Write-Host 'Building the layer (a few minutes the first time) ...'
    Push-Location $repo
    try {
        if ($Build -eq 'diag') { cargo build --locked --profile diag -p victory --features diagnostics }
        else { cargo build --release --locked -p victory }
    } finally { Pop-Location }
    if (-not (Test-Path $victory)) { Write-Host "The build did not make $victory."; return }
}
if (-not (Test-Path -LiteralPath $Exe)) { Write-Host "No $Exe."; return }
# Switches left over in this window are cleared; path settings stay (victory.toml gives them otherwise).
$paths = 'VICTORY_CONFIG', 'VICTORY_GAME_DIR', 'VICTORY_CACHE_DIR', 'VICTORY_DATA_DIR', 'VICTORY_STREAMLINE_DIR'
Get-ChildItem Env:VICTORY_* -ErrorAction SilentlyContinue | Where-Object { $_.Name -notin $paths } | ForEach-Object { Remove-Item "Env:$($_.Name)" }
foreach ($k in $settings.Keys) { Set-Item "Env:$k" $settings[$k] }

$logs = Join-Path $env:LOCALAPPDATA 'victory\logs'; New-Item -ItemType Directory -Force $logs | Out-Null
$log = Join-Path $logs ('foxhound-{0:yyyyMMdd-HHmmss}.log' -f (Get-Date))
$writer = [IO.StreamWriter]::new($log, $false, [Text.UTF8Encoding]::new($false)); $writer.AutoFlush = $true
$writer.WriteLine("# console=$console build=$Build switches: " + (($settings.GetEnumerator() | Sort-Object Name | ForEach-Object { "$($_.Name)=$($_.Value)" }) -join ' '))
Write-Host "Log: $log"
Push-Location $repo   # victory.toml is read from here
try { & $victory run $Exe --console $console --execute 2>&1 | ForEach-Object { $line = "$_"; $writer.WriteLine($line); $line } }
finally { Pop-Location; $writer.Dispose() }
