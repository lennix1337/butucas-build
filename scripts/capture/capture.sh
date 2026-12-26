#!/bin/bash
# One measured run: the game starts with A pressed through the start
# screen, and as soon as the world's frame rate holds still (after the load
# dip, some 70-85 s in) MEASURE seconds (20) are measured: frame times, the
# layer's lines, the GPU's and the PC's counters, a screenshot. Then the game
# is closed and report.py prints one line (p50/p95/p99). About 105 s a run.
# KEYS_UNTIL (120): seconds Enter navigates the menus; KEYS: custom inputs,
# with Enter navigation prepended if it does not contain Enter. NAVIGATE=0
# explicitly disables the automatic navigation (the gameplay gate still applies).
# Opt-in, each costing time or frames: TIMING=lists (the card's time per host
# list, two stamps a list, VICTORY_GPU_TIMING_LISTS), TIMING=lite (per command,
# short names, VICTORY_GPU_TIMING_LITE), TIMING=1 (the card timed per command,
# the whole run), PROFILE=1 (a CPU profile, wpr), TIMELINE=1 (3 frames at
# 85 s). FRAME_DIAGNOSE=1: QPC boundaries per release frame, analyzed offline.
# LIVE_LADDER=1: acquire focus once after the first rendered sample, wait
# for world draws, verify focus and camera acknowledgement, then settle
# for CAMERA_SETTLE (30) seconds of rotating gameplay. Observed focus loss
# rejects the run. A quick check: CAMERA_SETTLE=5 MEASURE=12.
# STRICT_PRELOAD=1: require a fresh certified pipeline receipt before gameplay.
# Only for LIVE_LADDER; never infer readiness from the player's exit code.
# LAB=ab (with LIVE_LADDER=1; set by scripts/lab/lab.py, not by hand): the run is
# an in-run A/B (`VICTORY_AB`), whose two sides share every second of the window.
# A build beside it slows both alike, so it is marked and not stopped, and the
# window may be long: GAME_MAX_S up to 600.
# ETW_HARDFAULT=1|CpuGpu: short, opt-in, elevated hard-fault/CPU/DXGI trace in the
# end of the measured window; ETW_SECONDS=20 bounds duration and memory pressure.
# MIN_FPS (5): a run whose world stays under it is stopped.
# EARLY_TELEMETRY=1: bounded low-rate GPU and host counter sampling from
# launch, including runs rejected before a measurement window. No ETW.
# RELEASE=1: the release build players run, with only its frame lines
# (`VICTORY_FRAME_TIMES`), not the diagnostics build.
# The frame pacer (`VICTORY_FRAME_PACER`, the player's F1 choice) is kept off, so that
# every figure is of the frames as they are ready; PACER=1 runs with it on, on purpose
# (its own log lines give the presented times beside the ready ones).
# Usage: [RELEASE=1] [QUICK=1] [PANEL=1] [TIMING=1|lite|lists] [PROFILE=1] [TIMELINE=1] [MEASURE=20] capture.sh <name> [VAR=value ...]
# NO_PACK=1: an executable without the replacement programs is meant (else refused, before the gate).
# PANEL=1: measure the player's saved launcher choices (panel.ps1 -Print).
# Explicit VAR=value arguments still win; without PANEL, old captures are unchanged.
# REFERENCE_SHA256: explicit archived release control, not a build of the
# current checkout. The copied executable must match this exact digest.
# CAPTURE_ROOT: absolute Git Bash path on a data volume for new captures
# and the fixed runner. The machine-wide lock/queue stay on D: for all roots.
# The whole script is read before it runs (the braces): a checkout
# edited or rebuilt while a run waits does not change that run.
{
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
name=${1:-run}; shift || true
root=${CAPTURE_ROOT:-/d/VIctory-data/profile}
# Paths enter a Windows single-quoted process identity query later. Refuse
# shell metacharacters and relative paths rather than changing its meaning.
[[ "$root" =~ ^/[a-zA-Z]/[a-zA-Z0-9_./-]+$ && "$name" =~ ^[a-zA-Z0-9_-]+$ ]] || { echo 'NOT RUN: invalid capture root or name'; exit 2; }
case "/$root/" in */../*|*/./*) echo 'NOT RUN: ambiguous capture root'; exit 2;; esac
mkdir -p "$root" || exit 2
D=$root/$name-$(date +%m%d-%H%M)
mkdir "$D" || { echo 'NOT RUN: capture directory exists or cannot be created'; exit 2; }
W=$(cygpath -w "$D")
L=/d/VIctory-data/data/last-diag.log
# Capture the panel's actual saved choices. The shell's default launch path does
# not read panel.json: without this, a Series X capture may silently use a
# different LOD, upscaler, frame-generation mode and window than the player.
if [ "${PANEL:-0}" = 1 ]; then
    panel_text=$(powershell -NoProfile -ExecutionPolicy Bypass -File "$(cygpath -w "$HERE/../panel.ps1")" -Print 2>"$D/panel-errors.txt") || {
        echo "$name: NOT RUN, cannot read the saved panel settings (see panel-errors.txt)"
        exit 2
    }
    panel_vars=()
    while IFS= read -r line; do
        line=${line%$'\r'}
        line=${line%%'    # launcher default:'*}
        case "$line" in VICTORY_*=*) panel_vars+=("$line");; esac
    done <<< "$panel_text"
    if [ "${#panel_vars[@]}" -lt 5 ]; then
        echo "$name: NOT RUN, saved panel returned too few settings"
        exit 2
    fi
    printf '%s\n' "${panel_vars[@]}" > "$D/panel-settings.txt"
    set -- "${panel_vars[@]}" "$@"
fi
MEASURE=${MEASURE:-20}
# Reuse the proven world/focus/deadline gates, but mark this run as a
# distinct diagnostic before any launch. It is never a ladder control.
case "${DIAGNOSTIC_MOVE:-0}" in
    0) ;;
    1) [ "${LIVE_LADDER:-0}" = 1 ] || { echo 'NOT RUN: DIAGNOSTIC_MOVE requires world-gated release capture'; exit 2; }
       printf 'scope=movement-diagnostic-not-control\n' > "$D/diagnostic-movement.txt" ;;
    *) echo 'NOT RUN: invalid DIAGNOSTIC_MOVE'; exit 2 ;;
esac
if [ "${LIVE_LADDER:-0}" = 1 ]; then
    [ "${RELEASE:-0}" = 1 ] && [ "${FRAME_DIAGNOSE:-0}" = 1 ] && [ "${NAVIGATE:-1}" = 1 ] && [ -z "${KEYS:-}" ] || {
        echo "$name: NOT RUN, LIVE_LADDER requires a release/quick QPC capture and automatic navigation only"
        exit 2
    }
    MEMORY_SERIES=1
    KEYS_UNTIL=${WORLD_TIMEOUT:-270}
    GAME_MAX_S=${GAME_MAX_S:-200}
fi
case "${LAB:-}" in
    '') game_max_most=200 ;;
    ab) [ "${LIVE_LADDER:-0}" = 1 ] || { echo "$name: NOT RUN, LAB=ab is a world-gated run (LIVE_LADDER=1)"; exit 2; }
        game_max_most=600 ;;
    *) echo "$name: NOT RUN, invalid LAB"; exit 2 ;;
esac
if [ -n "${GAME_MAX_S:-}" ]; then
    [[ "$GAME_MAX_S" =~ ^[0-9]+$ ]] && [ "$GAME_MAX_S" -ge 20 ] && [ "$GAME_MAX_S" -le "$game_max_most" ] ||
        { echo "$name: NOT RUN, GAME_MAX_S must be between 20 and $game_max_most seconds"; exit 2; }
fi
# A window that cannot fit is refused here, not when the game has been up for two minutes (23/12: 85 s asked of a cap of 200, stopped
# at 110). The street stands some 85 to 100 s after the start of the game.
if [ -n "${GAME_MAX_S:-}" ] && [[ "${MEASURE:-0}" =~ ^[0-9]+$ ]] && [ $(( 105 + ${CAMERA_SETTLE:-0} + ${MEASURE:-0} + 8 )) -gt "$GAME_MAX_S" ]; then
    echo "$name: NOT RUN, ${MEASURE} s of measuring do not fit in GAME_MAX_S=$GAME_MAX_S (105 s to the street, ${CAMERA_SETTLE:-0} to settle, 8 to end)"; exit 2
fi
if [ "${ETW_HARDFAULT:-0}" != 0 ] && [ "${PROFILE:-0}" = 1 ]; then
    echo "$name: NOT RUN, use either PROFILE=1 or ETW_HARDFAULT, not both (one global WPR session)"
    exit 2
fi
case "${ETW_HARDFAULT:-0}" in
    0|1|Cpu|CpuGpu) ;;
    *) echo "$name: NOT RUN, ETW_HARDFAULT must be 0, 1, Cpu or CpuGpu"; exit 2 ;;
esac
if [ "${ETW_HARDFAULT:-0}" != 0 ] && ! [[ "${ETW_SECONDS:-20}" =~ ^[1-9][0-9]*$ ]]; then
    echo "$name: NOT RUN, ETW_SECONDS must be a positive whole number"
    exit 2
fi
BUILD=diag; [ "${RELEASE:-0}" = 1 ] && BUILD=release
# QUICK=1: the quick builds (Cargo.toml [profile.quick]), no cross-crate link step.
if [ "${QUICK:-0}" = 1 ]; then BUILD=quick-diag; [ "${RELEASE:-0}" = 1 ] && BUILD=quick; fi
# The diag launcher writes its log under VICTORY_DATA_DIR: a run that sets it was read from
# the last run's log and stopped at "0 fps" (g1-1129-1458).
for a in "$@"; do case $a in VICTORY_DATA_DIR=*) [ $BUILD = diag ] || [ $BUILD = quick-diag ] && L=$(cygpath -u "${a#*=}")/last-diag.log;; esac; done
# Flight traces are written beside VICTORY_LOG_FILE; keep each opt-in frame
# capture's log and flight snapshots together, not in the shared log folder.
if [ "${FRAME_DIAGNOSE:-0}" = 1 ]; then
    case "$BUILD" in release|quick) L="$D/game.log" ;; esac
fi
navigation_keys() {
    for t in $(seq 5 5 "${KEYS_UNTIL:-120}"); do printf '%d-%d:Enter,' "$t" "$((t+3))"; done
}
if [ "${NAVIGATE:-1}" != 0 ]; then
    # An explicit camera-only KEYS must not bypass the menu. Preserve its
    # timing, and do not add Enter when the caller already scripted it.
    if [ -z "${KEYS:-}" ]; then
        KEYS=$(navigation_keys); KEYS=${KEYS%,}
    elif ! [[ ",$KEYS," =~ :[Ee]nter([+,]|$) ]]; then
        KEYS="$(navigation_keys)$KEYS"
    fi
else
    KEYS=${KEYS:-}
fi
# Preserve the exact scripted camera/input path beside the measured window:
# a screenshot alone cannot prove that the same camera motion was requested.
printf '%s\n' "$KEYS" > "$D/scripted-keys.txt"
printf '%s\n' "$@" > "$D/requested-settings.txt"
# The exe is checked and copied now, when the run is asked for: the run
# measures this build even if the checkout is rebuilt while it waits for
# the lock (Play-VIctory.cmd runs VICTORY_RUNNER). All of it before the gate
# below: a refused run takes no place in the day's budget.
# The build Cargo made: CARGO_TARGET_DIR when it is set (worktrees share one).
T=$(cygpath -u "${CARGO_TARGET_DIR:-$HERE/../../target}")
exe="$T/$BUILD/victory.exe"
[ -f "$exe" ] || { echo "$name: NOT RUN, no $exe"; exit 2; }
# An exe without the replacement programs (replace.rs `PACK_MARK`) does not draw what the player's does: refused,
# unless NO_PACK=1 says it is meant or the run brings its own folder.
packed=1; grep -aq 'replacement pack none' "$exe" && packed=0
own=0; for a in "$@"; do case $a in VICTORY_SHADER_REPLACE_DIR=?*) own=1;; esac; done
if [ $packed = 0 ] && [ $own = 0 ] && [ "${NO_PACK:-0}" != 1 ]; then
    echo "$name: NOT RUN, $exe holds no replacement programs (built without VICTORY_REPLACE_PACK_DIR, docs/lab.md); NO_PACK=1 if that is meant"
    exit 2
fi
# What the exe is built from: the sources, the title files it embeds and, when it holds a pack, the folder of the
# replacement programs (VICTORY_REPLACE_PACK_DIR, else the one scripts/pgo.sh finds beside the data folder).
data=${VICTORY_DATA_DIR:-D:/VIctory-data/data}
pack=${VICTORY_REPLACE_PACK_DIR:-$(dirname "$(cygpath -m "$data")")/shaders-replace/out}
[ $packed = 1 ] && [ -d "$pack" ] || pack=
newer=$(cd "$HERE/../.." && { find crates apps -name '*.rs' -newer "$exe" -print -quit
    find compat title.toml bcpack-tables.bin -newer "$exe" -print -quit
    [ -z "$pack" ] || find "$(cygpath -u "$pack")" -newer "$exe" -print -quit; } | sed -n 1p)
if [ -n "${REFERENCE_SHA256:-}" ]; then
    [ "${LIVE_LADDER:-0}" = 1 ] && [ "$BUILD" = release ] && [[ "$REFERENCE_SHA256" =~ ^[a-fA-F0-9]{64}$ ]] || {
        echo "$name: NOT RUN, REFERENCE_SHA256 requires a live release control and an exact SHA-256"
        exit 2
    }
elif [ -n "$newer" ]; then
    echo "$name: NOT RUN, $T/$BUILD/victory.exe is older than $newer (rebuild it)"
    exit 2
fi
cp "$T/$BUILD/victory.exe" "$D/" || { echo "$name: NOT RUN, no $T/$BUILD/victory.exe"; exit 2; }
cp "$T/$BUILD/victory.pdb" "$D/" 2>/dev/null
sha256sum "$D/victory.exe" > "$D/binary-sha256.txt"
if [ -n "${REFERENCE_SHA256:-}" ]; then
    actual=$(awk '{print $1}' "$D/binary-sha256.txt")
    [ "$actual" = "${REFERENCE_SHA256,,}" ] || { echo "$name: NOT RUN, archived reference SHA-256 mismatch"; exit 2; }
    printf 'archived_reference=true\nsha256=%s\ncurrent_checkout_build=false\n' "$actual" > "$D/archived-reference.txt"
fi
printf 'profile=%s\npanel=%s\nmeasure_seconds=%s\nstart_after_seconds=%s\n' \
    "$BUILD" "${PANEL:-0}" "$MEASURE" "${AT:-0}" > "$D/capture-mode.txt"
# Whether the game may be opened at all: a reason, the day's budget, nobody at the PC, the player's settings.
python -B -I "$(cygpath -w "$HERE/../lab/gate.py")" "$name" "$@" || exit 2
# One game at a time on this PC: wait for another run (another
# session's or worktree's) to end rather than closing it. The lock keeps
# two waiting runs from starting together.
LOCK=/d/VIctory-data/capture.lock
# The holder's shell id is kept beside the lock: a lock whose holder is
# gone was left by a run that was killed. A long run's lock is not taken.
# First asked, first run: each waiting run leaves a ticket (its time and
# shell id); only the oldest live ticket may take the lock.
Q=/d/VIctory-data/capture.queue; mkdir -p "$Q"
me="$(date +%s%N)-$$"; : > "$Q/$me"
LOCKED=0
watchdog_pid=""
early_telemetry_pids=()
ETW_STARTED=0
ETW_STATUS="$D/etw-hardfault-status.txt"
etw_stop() {
    [ "$ETW_STARTED" = 1 ] || return 0
    echo "stop_requested_unix=$(date +%s)" >> "$ETW_STATUS"
    if wpr -stop "$W\\cpu-hardfault.etl" > "$D/etw-stop.log" 2>&1; then
        ETW_STARTED=0
        echo "result=stopped; etl=cpu-hardfault.etl" >> "$ETW_STATUS"
    else
        echo 'result=STOP_FAILED; check etw-stop.log and wpr -status (do not cancel another trace)' >> "$ETW_STATUS"
        return 1
    fi
}
# Over ssh this shell is in Windows session 0, which has no desktop: a game
# started from it gets no swap chain and another adapter (run rt1-timing: NGX
# refused the hardware, the title fell at 60 s and the pipeline library was
# written over for that adapter). There the game and the screenshot are started
# on the logged-on desktop by a scheduled task (/it: only in the interactive
# session, as the same user; it starts nothing if nobody is logged on).
SESSION=$(powershell -NoProfile -Command '(Get-Process -Id $PID).SessionId' 2>/dev/null | tr -d '\r')
TASKS=()
st() { MSYS_NO_PATHCONV=1 MSYS2_ARG_CONV_EXCL='*' schtasks "$@" >/dev/null 2>&1; }
# desk <word> <file.cmd>: runs the file on the desktop and does not wait for it.
desk() {
    local tn="VIctory-$1-$$"
    TASKS+=("$tn")
    powershell -NoProfile -ExecutionPolicy Bypass -File "$(cygpath -w "$HERE/desk.ps1")" "$tn" "$(cygpath -w "$2")" >/dev/null 2>&1
}
stop_watchdog() {
    if [ -n "$watchdog_pid" ]; then
        kill "$watchdog_pid" 2>/dev/null || true
        wait "$watchdog_pid" 2>/dev/null || true
        watchdog_pid=""
    fi
}
stop_early_telemetry() {
    local pid
    for pid in "${early_telemetry_pids[@]}"; do
        # Only signal a still-running job of this shell, not an old PID
        # whose sampler already completed.
        if jobs -pr | grep -Fxq "$pid"; then kill "$pid" 2>/dev/null || true; fi
        wait "$pid" 2>/dev/null || true
    done
    early_telemetry_pids=()
}
cleanup() {
    # The deadline belongs to this run, not a later capture using runner/victory.exe.
    stop_watchdog
    # An early abort can bypass stop(): close only the original PID/start-ticks
    # pair. Before the runner starts, kill_mine may not yet be defined.
    if declare -F kill_mine >/dev/null; then kill_mine; fi
    if declare -F stop_early_telemetry >/dev/null; then stop_early_telemetry; fi
    # A successful WPR start belongs to this capture and must be stopped even
    # on a crash or Ctrl+C. Never cancel a WPR session we did not start.
    if [ "$ETW_STARTED" = 1 ]; then etw_stop || true; fi
    # (A task taken away does not end what it started.) Ended first, so it
    # cannot start the game again once the run has closed it.
    for tn in "${TASKS[@]}"; do st /end /tn "$tn"; st /delete /f /tn "$tn"; done
    rm -f "${Q:?}/${me:?}"
    if [ "$LOCKED" = 1 ]; then
        rm -f "$LOCK.pid"
        rmdir "$LOCK" 2>/dev/null
    fi
}
trap cleanup EXIT
first() {
    for t in $(ls "$Q" | LC_ALL=C sort); do
        kill -0 "${t##*-}" 2>/dev/null && { echo "$t"; return; }
        rm -f "${Q:?}/${t:?}"
    done
}
until [ "$(first)" = "$me" ] && mkdir "$LOCK" 2>/dev/null; do
    holder=$(cat "$LOCK.pid" 2>/dev/null)
    if [ -n "$holder" ]; then
        kill -0 "$holder" 2>/dev/null || { rmdir "$LOCK" 2>/dev/null; rm -f "$LOCK.pid"; }
    else
        [ -n "$(find "$LOCK" -maxdepth 0 -mmin +30 2>/dev/null)" ] && rmdir "$LOCK" 2>/dev/null
    fi
    sleep 5
done
LOCKED=1
echo $$ > "$LOCK.pid"
rm -f "${Q:?}/${me:?}"
# A game started from an earlier run's copy (under profile\) is an orphan once
# we hold the lock: its run is over, yet its desktop task can start it again
# after the run closed it (gputime-1127-1951 held leave1 for 20 minutes so).
# Games started from anywhere else are someone's and are waited for.
# A warming of the lab (scripts/lab/resident.py) can be a victory.exe: it leaves for the capture lock, within a moment.
warmer=$(cat /d/VIctory-data/lab/warm.lock 2>/dev/null | tr -dc 0-9)
for _ in $(seq 50); do
    [ -n "$warmer" ] && MSYS_NO_PATHCONV=1 tasklist /fi "PID eq $warmer" | grep -qi victory || break
    sleep 0.2
done
if [ "${LIVE_LADDER:-0}" = 1 ]; then
    if tasklist | grep -qi 'victory.exe'; then
        echo "$name: NOT RUN, another victory process exists; no process stopped"
        exit 2
    fi
else
    powershell -NoProfile -Command "Get-Process victory -ErrorAction SilentlyContinue | Where-Object Path -like 'D:\VIctory-data\profile\*' | Stop-Process -Force" >/dev/null 2>&1
fi
while tasklist | grep -qi "victory.exe"; do sleep 5; done
# SAVE_FROM=<folder> SAVE_TO=<folder>: the run starts from a copy of that save. Copied here, under
# the lock: runs that did it while they waited wiped each other's copy and did not run (ntm0 and
# ntm2 of 30/11).
if [ -n "${SAVE_FROM:-}" ]; then
    if [ "${LIVE_LADDER:-0}" = 1 ]; then
        [ ! -e "${SAVE_TO:?}" ] || { echo "$name: NOT RUN, save destination already exists"; exit 3; }
    else
        for _ in $(seq 15); do rm -rf "${SAVE_TO:?}" 2>/dev/null && break; sleep 2; done
    fi
    mkdir -p "$SAVE_TO" && cp -r "$SAVE_FROM"/. "$SAVE_TO"/ && diff -rq "$SAVE_FROM" "$SAVE_TO" >/dev/null ||
        { echo "$name: NOT RUN, the save was not copied"; exit 3; }
fi
# A build running beside the game slows it: wait for the PC to be quiet
# (1 minute at most, then measured anyway and said; agents build all the time).
for _ in $(seq 12); do tasklist | grep -qiE "^(rustc|cargo|link)\.exe" || break; sleep 5; done
if tasklist | grep -qiE "^(rustc|cargo|link)\.exe"; then
    echo "$name: a build was running during the run"
    [ "${LIVE_LADDER:-0}" != 1 ] || [ "${LAB:-}" = ab ] || exit 2
fi
# The game runs from one path for every run (the copy made when the run was asked
# for, copied there now, under the lock): the driver keeps its compiled shaders per
# program path, so a fresh path each run measured a cold driver cache, the driver's
# compiler threads taking ~0.75 of a core through the measure (prof2-1128-0019).
# FRESH_PATH=1 runs the copy in $W as before (a cold driver cache on purpose).
R=$root/runner; RW=$(cygpath -w "$R")
if [ "${FRESH_PATH:-0}" = 1 ]; then RW=$W; else mkdir -p "$R" && cp "$D/victory.exe" "$R/victory.exe"; fi
# A scrolling log window covers the game in screenshots and adds unrelated
# changes to a screen recording. Keep the file log, with no window by default.
log_window=${VICTORY_LOG_WINDOW:-0}
for a in "$@"; do case $a in VICTORY_LOG_WINDOW=*) log_window=${a#*=};; esac; done
extra=(VICTORY_RUNNER="$RW\victory.exe" VICTORY_LOG_WINDOW="$log_window")
# (A variable of its own, which the F1 menu's saved choices cannot put back.)
if [ "${PACER:-0}" = 1 ]; then extra+=(VICTORY_FRAME_PACER=1); else extra+=(VICTORY_FRAME_PACER_OFF=1); fi
# This run's game: the copy it runs. Another session's game (a replay, a run
# of its own) is neither stopped nor measured.
mine="Get-Process victory -ErrorAction SilentlyContinue | Where-Object Path -eq '$RW\victory.exe'"
# The runner's process PATH is the identity check. Record its PID at first
# observation; never infer a flight dump's owner from the newest file alone.
game_pid=""
game_started_ticks=""
owned_query() {
    [[ "$game_pid" =~ ^[0-9]+$ && "$game_started_ticks" =~ ^[0-9]+$ ]] || return 1
    # Do not derive ownership from a mutable query (or the first process at a
    # reused path). The PID and creation ticks are pinned at initial capture.
    printf "Get-Process -Id %s -ErrorAction SilentlyContinue | Where-Object { \$_.Path -eq '%s' -and \$_.StartTime.ToUniversalTime().Ticks -eq %s }" "$game_pid" "$RW\victory.exe" "$game_started_ticks"
}
kill_mine() {
    local owned
    owned=$(owned_query) || return 0
    powershell -NoProfile -Command "\$p=$owned | Select-Object -First 1; if (\$p) { \$p | Stop-Process -Force }" >/dev/null 2>&1
}
alive() {
    local found id ticks
    local query
    query=$(owned_query) || query="$mine | Select-Object -First 1"
    found=$(powershell -NoProfile -Command "$query | Select-Object -First 1 | ForEach-Object { '{0}:{1}' -f \$_.Id, \$_.StartTime.ToUniversalTime().Ticks }" 2>/dev/null | tr -d '\r\n')
    [[ "$found" =~ ^[0-9]+:[0-9]+$ ]] || return 1
    id=${found%%:*}
    ticks=${found#*:}
    if [ -z "$game_pid" ]; then
        game_pid="$id"
        game_started_ticks="$ticks"
        printf '%s\n' "$game_pid" > "$D/game.pid"
        printf '%s\n' "$game_started_ticks" > "$D/game.started-ticks"
        if [ "${MEMORY_SERIES:-0}" = 1 ]; then
            python -B -I "$HERE/memory_series.py" "$game_pid" "$game_started_ticks" > "$D/memory-series.csv" 2> "$D/memory-series-errors.txt" &
        fi
    fi
    [ "$id" = "$game_pid" ] && [ "$ticks" = "$game_started_ticks" ]
}
copy_flights() {
    # Flight writes beside the title's effective log. The launcher can choose
    # its own log under runner even when VICTORY_LOG_FILE was set to $D.
    # Copy only files with the verified PID, created during THIS run, after
    # termination. The Python helper checks JSON completeness and never
    # overwrites an archived capture or touches other PID's files.
    if [ -z "$game_pid" ]; then
        printf '%s\n' '{"result":"SKIPPED_NO_VERIFIED_GAME_PID; no files copied"}' > "$D/flight-copy-status.json"
    elif [ "$RW" = "$W" ]; then
        printf '%s\n' '{"result":"DIRECT_TO_CAPTURE; no runner copy needed"}' > "$D/flight-copy-status.json"
    elif ! python -B -I "$HERE/frame_diagnose.py" "$(cygpath -w "$D")" \
            --copy-flight-only --runner-dir "$(cygpath -w "$R")" \
            --game-pid "$game_pid" --run-start-unix "$t0" \
            > "$D/flight-copy-status.json" 2> "$D/flight-copy-errors.txt"; then
        echo "$name: flight copy failed (inspect flight-copy-errors.txt); no other PID was copied"
    fi
}
[ "${TIMING:-0}" = 1 ] && extra+=(VICTORY_GPU_TIMING=1)
[ "${TIMING:-0}" = lite ] && extra+=(VICTORY_GPU_TIMING_LITE=1)
[ "${TIMING:-0}" = lists ] && extra+=(VICTORY_GPU_TIMING_LISTS=1)
if [ "${FRAME_DIAGNOSE:-0}" = 1 ]; then
    case "$BUILD" in release|quick) extra+=(VICTORY_FRAME_QPC=1) ;; esac
fi
[ "${TIMELINE:-0}" = 1 ] && extra+=(VICTORY_TIMELINE="85,3,$W\timeline.json")
# The flight recorder's rings are written in the middle of the measure window (the game is ended without a
# normal exit, which would write them): seconds of the run, FLIGHT_DUMP_AT=<s>[,<s>] to change, 0 for none.
fda="${FLIGHT_DUMP_AT:-$(( ${AT:-0} + MEASURE / 2 ))}"
# A live ladder's camera turns from second 63 to 115 of the run: the rings hold 20 s, so two dumps cover it.
[ "${LIVE_LADDER:-0}" = 1 ] && fda="${FLIGHT_DUMP_AT:-88,106}"
[ "$fda" != 0 ] && extra+=(VICTORY_FLIGHT_DUMP_AT="$fda")
run=".\Play-VIctory.cmd diag"
if [ $BUILD = release ] || [ $BUILD = quick ]; then
    # The gameplay gate reads draws/frame from this target. A custom census
    # log filter must not silently remove the proof that the world was entered.
    log_filter=${CAPTURE_LOG:-warn}
    if [ "${LIVE_LADDER:-0}" = 1 ]; then
        log_filter="$log_filter,victory_hle::modules::gameinput=info"
        extra+=("VICTORY_CAPTURE_CAMERA_TRIGGER=$W\\camera.trigger")
        if [ "${DIAGNOSTIC_MOVE:-0}" = 1 ]; then
            extra+=(VICTORY_CAPTURE_MOVE_DIAG=1 VICTORY_CAMERA_MOTION_DIAG=1)
            log_filter="$log_filter,victory_gpu::fg_cam=info"
        else
            extra+=(VICTORY_CAPTURE_MOVE_DIAG=0)
        fi
        if [ "${HITCH_DIAG:-0}" = 1 ]; then
            extra+=(VICTORY_HITCH_FLIGHT_50=1 VICTORY_FLIGHT_ON_SEVERE_DROP=1 VICTORY_FLIGHT_QPC_ANCHOR=1 "VICTORY_HITCH_GAMEPLAY_MARKER=$W\\gameplay-start-ns")
        fi
    fi
    case ",$log_filter," in
        *,victory_gpu::frames=info,*) ;;
        *) log_filter="$log_filter,victory_gpu::frames=info" ;;
    esac
    # The flight recorder's line, one a second: the card's time by kind of send, DLSS and the idle time.
    # It is stamped in every build already, and without this filter a release run cannot say whether its
    # frame was card work or a card that waited.
    case ",$log_filter," in
        *,victory_gpu::flight=info,*) ;;
        *) log_filter="$log_filter,victory_gpu::flight=info" ;;
    esac
    extra+=(VICTORY_FRAME_TIMES=1 "VICTORY_LOG=$log_filter" "VICTORY_LOG_FILE=$(cygpath -w "$L")")
    run=".\Play-VIctory.cmd"
fi
# Translations are keyed by the translator's own sources and by the switches, so the
# first run after a build that changed the translator starts cold: fixon-1128-1130 had
# 18.6 s of freezes in its load and p95 65 ms, against 3-4 s warm (ldA*-1128-11xx).
# The runner copy is preloaded (every shader translated, the known pipelines built,
# through the launcher so the settings are this run's) when this exe and these
# switches were not the last ones preloaded; work already cached is skipped.
# PRELOAD=0 never, PRELOAD=1 always.
PS=$R/preloaded
preload_extra=()
require_preload_receipt() {
    [ "${STRICT_PRELOAD:-0}" != 1 ] || {
        [ -f "$D/preload-ready.txt" ] && printf 'VICTORY_PRELOAD_READY_V1\n' | cmp -s - "$D/preload-ready.txt"
    }
}
case "${STRICT_PRELOAD:-0}" in
    0) ;;
    1) [ "${LIVE_LADDER:-0}" = 1 ] && [ "${PRELOAD:-1}" = 1 ] && [ ! -e "$D/preload-ready.txt" ] || {
           echo "$name: NOT RUN, strict preload requires a live ladder and a fresh forced preload"
           exit 2
       }
       PRELOAD=1
       preload_extra+=("VICTORY_PRELOAD_READY_RECEIPT=$W\\preload-ready.txt") ;;
    *) echo "$name: NOT RUN, invalid STRICT_PRELOAD"; exit 2 ;;
esac
key=$( { sha256sum "$D/victory.exe" | cut -c1-64; printf '%s\n' "$@" | LC_ALL=C sort; } | sha256sum | cut -c1-64)
if [ "${PRELOAD:-auto}" = 1 ] || { [ "${PRELOAD:-auto}" = auto ] && [ "$key" != "$(cat "$PS" 2>/dev/null)" ]; }; then
    p0=$(date +%s)
    if [ "$SESSION" = 0 ]; then
        # session 0 has no desktop: the preload runs as a task on it, like the game,
        # and writes its exit code to a file this shell waits for (15 minutes at most).
        rm -f "$D/preload.done"
        {
            printf '@echo off\r\ncd /d "%s"\r\n' "$(cygpath -w "$HERE/../..")"
            for v in "$@" "${extra[@]}" "${preload_extra[@]}" VICTORY_PRELOAD_ONLY=1; do printf 'set "%s"\r\n' "$v"; done
            printf 'call %s >nul 2>&1\r\necho %%errorlevel%% > "%s"\r\n' "$run" "$(cygpath -w "$D/preload.done")"
        } > "$D/preload.cmd"
        if desk preload "$D/preload.cmd"; then
            while [ ! -s "$D/preload.done" ] && [ $(( $(date +%s) - p0 )) -lt 900 ]; do sleep 5; done
        fi
        if [ "$(tr -dc 0-9 < "$D/preload.done" 2>/dev/null)" = 0 ] && require_preload_receipt; then
            echo "$key" > "$PS"
            echo "$name: preloaded on the desktop in $(( $(date +%s) - p0 )) s"
        else
            echo "$name: the preload on the desktop failed, timed out or lacked its required receipt after $(( $(date +%s) - p0 )) s (see last-preload.log)"
            [ "${LIVE_LADDER:-0}" != 1 ] || exit 2
        fi
    else
        if ( cd "$HERE/../.." && env "$@" "${extra[@]}" "${preload_extra[@]}" VICTORY_PRELOAD_ONLY=1 cmd //c "$run" >/dev/null 2>&1 ) && require_preload_receipt; then
            echo "$key" > "$PS"
            echo "$name: preloaded in $(( $(date +%s) - p0 )) s"
        else
            echo "$name: the preload failed or lacked its required receipt after $(( $(date +%s) - p0 )) s (see last-preload.log)"
            [ "${LIVE_LADDER:-0}" != 1 ] || exit 2
        fi
    fi
fi
# The preload above is this script's (PRELOAD=0 never): the launcher's own one at the start is not wanted.
extra+=(VICTORY_PRELOAD_AUTO=0)
# The capture runner alone owns optional pre-launch cleaning. In particular,
# CLEAN=0 must not be undone by the nested player launcher.
extra+=(VICTORY_CLEAN_MEMORY=0)
# Memory is cleaned before the game starts (scripts/clean-memory.ps1: an
# active matching runner blocks cleanup; working sets trimmed, the modified list written and
# the low-priority standby purged). base-a-1128-1329, right after a 656 s
# preload, paged hard (10,371 pages read a second against 1,380 in live-main,
# 1.1 to 2.0 GiB free, an 8.7 s streaming freeze, p95 60.5 ms); base-b of the
# same exe right after it measured p95 46.1. CLEAN=0 leaves memory alone.
settle0=$(date +%s)
if [ "${CLEAN:-1}" != 0 ]; then
    powershell -NoProfile -ExecutionPolicy Bypass -File "$(cygpath -w "$HERE/../clean-memory.ps1")" -Runner "$(cygpath -w "$R/victory.exe")" 2>/dev/null | tr -d '\r' | sed "s/^/$name: /"
    if [ "${PIPESTATUS[0]}" != 0 ]; then echo "$name: NOT RUN, memory cleanup refused"; exit 2; fi
fi
powershell -NoProfile -Command "\$c=(Get-Counter '\Memory\Available MBytes','\Memory\Committed Bytes','\Memory\Commit Limit','\Memory\Standby Cache Normal Priority Bytes','\Memory\Standby Cache Reserve Bytes').CounterSamples; 'memory at the start: {0:N1} GB available, {1:N1} of {2:N1} GB committed, {3:N1} GB standby (settled in $(( $(date +%s) - settle0 )) s)' -f (\$c[0].CookedValue/1024), (\$c[1].CookedValue/1GB), (\$c[2].CookedValue/1GB), ((\$c[3].CookedValue+\$c[4].CookedValue)/1GB)" 2>/dev/null | tr -d '\r' | tee "$D/memstart.txt" | sed "s/^/$name: /"
t0=$(date +%s)
if [ "${EARLY_TELEMETRY:-0}" = 1 ] && [ -n "${GAME_MAX_S:-}" ]; then
    printf 'start_unix=%s\nmax_samples=%s\n' "$t0" "$GAME_MAX_S" > "$D/early-telemetry.txt"
    nvidia-smi dmon -s putcm -o DT -c "$GAME_MAX_S" > "$D/gpu-early.txt" 2>&1 &
    early_telemetry_pids+=("$!")
    typeperf '\Memory\Pages Input/sec' '\Memory\Available MBytes' '\Memory\Committed Bytes' '\Processor(_Total)\% Processor Time' '\System\Processor Queue Length' '\Processor Information(_Total)\% Processor Performance' -si 1 -sc "$GAME_MAX_S" > "$D/host-early.csv" 2>&1 &
    early_telemetry_pids+=("$!")
fi
: > "$L.start"   # the log is rewritten by the run; its age tells it is this run's
if [ "$SESSION" = 0 ]; then
    # The task's shell has none of this one's variables: they go in the file.
    {
        printf '@echo off\r\ncd /d "%s"\r\n' "$(cygpath -w "$HERE/../..")"
        for v in "$@" "${extra[@]}" "VICTORY_KEYS=$KEYS"; do printf 'set "%s"\r\n' "$v"; done
        printf 'call %s >nul 2>&1\r\n' "$run"
    } > "$D/run.cmd"
    desk game "$D/run.cmd" || { echo "$name: NOT RUN, no task on the desktop (is the user logged on?)"; exit 2; }
else
    ( cd "$HERE/../.." && env "$@" "${extra[@]}" VICTORY_KEYS="$KEYS" \
        cmd //c "$run" >/dev/null 2>&1 & )
fi
echo "$t0" > "$D/t0"
# GAME_MAX_S is a hard game-process cap, including world warmup and measurement.
# The watchdog checks both executable path and the original PID/start time so it
# cannot terminate another capture or the player's own game after this run ends.
if [ -n "${GAME_MAX_S:-}" ]; then
    (
        sleep "$GAME_MAX_S"
        powershell -NoProfile -Command "\$expected=Get-Content '$(cygpath -w "$D/game.pid")' -ErrorAction SilentlyContinue | Select-Object -First 1; \$started=Get-Content '$(cygpath -w "$D/game.started-ticks")' -ErrorAction SilentlyContinue | Select-Object -First 1; \$p=$mine | Where-Object { \$_.StartTime.ToUniversalTime() -ge [DateTimeOffset]::FromUnixTimeSeconds($t0).UtcDateTime -and ([string]\$_.Id -eq [string]\$expected) -and ([string]\$_.StartTime.ToUniversalTime().Ticks -eq [string]\$started) }; if (\$p) { \$p | Stop-Process -Force; 'WATCHDOG_STOPPED_OWNED_GAME' }" \
            > "$D/game-deadline.txt" 2>&1
    ) &
    watchdog_pid=$!
fi
# The fps samples (one each 5 s) since the start, oldest first.
samples() { [ "$L" -nt "$L.start" ] && sed 's/\x1b\[[0-9;]*m//g' "$L" | grep -oE '[0-9.]+ fps, [0-9.]+ ms/frame \(' | awk '{print $1}'; }
# The same lines' fps and draws a frame (-1 where the line has none: a
# release build from before its line had them).
worlds() { [ "$L" -nt "$L.start" ] && sed 's/\x1b\[[0-9;]*m//g' "$L" | grep -E '[0-9.]+ fps, [0-9.]+ ms/frame \(' |
    awk '{ f = ""; d = -1; for (i = 2; i <= NF; i++) { if ($i == "fps," && f == "") f = $(i-1); if ($i == "draws/frame" || $i == "draws/frame,") d = $(i-1) + 0 } if (f != "") print f, d }'; }
stop() {
    [ "$L" = "$D/game.log" ] || cp "$L" "$D/game.log" 2>/dev/null
    kill_mine
    copy_flights
    echo "$name: STOPPED at $(( $(date +%s) - t0 )) s: $1"
    exit 1
}
within_game_deadline() {
    [ -z "${GAME_MAX_S:-}" ] || [ $(( $(date +%s) - t0 )) -lt "$GAME_MAX_S" ] ||
        stop "game deadline reached (${GAME_MAX_S}s)"
}
# The measurement gate MUST prove gameplay using recent draws/frame samples.
# Neither a menu at a steady 60 fps nor an unknown-draws release log qualifies.
# The samples must be consecutive world lines and the last three within 10%.
# Keep this pure so the synthetic-log regression can exercise it without a game.
gameplay_status() {
    awk -v w="${WORLD_DRAWS:-1000}" -v s="${WORLD_SETTLE:-6}" '
        { if ($2 >= w) { a[++n] = $1; } else { n = 0; delete a; } }
        END {
            if (n < s || n < 3) { print "wait"; exit }
            lo = a[n]; hi = a[n];
            for (i = n - 2; i < n; i++) { if (a[i] < lo) lo = a[i]; if (a[i] > hi) hi = a[i] }
            print (lo > 0 && hi <= lo * 1.10 ? "steady" : "wait")
        }'
}
gameplay_recent() {
    # After AT, a spinning camera legitimately changes frame rate. Require
    # recent world draws, not a second stable-FPS test. A return to the menu
    # resets the consecutive count and can never be a measured gameplay run.
    awk -v w="${WORLD_DRAWS:-1000}" -v s="${WORLD_SETTLE:-6}" '
        { if ($2 >= w) { n++ } else { n = 0 } }
        END { print (n >= s ? "world" : "wait") }'
}
gameplay_entered() {
    # Two successive world samples: enough to start rotation, not enough
    # to measure. The 30s of subsequent rotation must settle separately.
    awk -v w="${WORLD_DRAWS:-1000}" '
        { if ($2 >= w) { n++ } else { n = 0 } }
        END { print (n >= 2 ? "world" : "wait") }'
}
gameplay_retained() {
    # Once world entry is proven, tolerate one low-draw sample during rotation
    # (a camera can face a low-complexity view). Two consecutive lows revoke
    # the gate. The offline receipt still checks draw and pipeline evidence.
    awk -v w="${WORLD_DRAWS:-1000}" '
        { if ($2 >= w) { seen = 1; low = 0 } else { low++ } }
        END { print (seen && low < 2 ? "world" : "wait") }'
}
focus_pid() {
    powershell -NoProfile -Command '
        Add-Type -Namespace Capture -Name Foreground -MemberDefinition @"
        [System.Runtime.InteropServices.DllImport("user32.dll")]
        public static extern System.IntPtr GetForegroundWindow();
        [System.Runtime.InteropServices.DllImport("user32.dll")]
        public static extern uint GetWindowThreadProcessId(System.IntPtr window, out uint pid);
"@
        $window = [Capture.Foreground]::GetForegroundWindow()
        [uint32] $process = 0
        [void] [Capture.Foreground]::GetWindowThreadProcessId($window, [ref] $process)
        Write-Output $process
    ' 2>/dev/null | tr -d '\r\n'
}
ladder_focus_since=""
ladder_worlds_before=0
ladder_focus_fail() {
    printf 'focus_failure=%s\n' "$1" >> "$D/focus-status.txt"
    # Do not leave an apparently admitted window if focus was lost inside it.
    if [ -f "$D/window" ]; then
        cp "$D/window" "$D/window-rejected-focus" 2>/dev/null || true
        rm -f "$D/window"
    fi
    stop "$1"
}
ladder_focus_acquire() {
    [ -z "$ladder_focus_since" ] || ladder_focus_fail "repeated ladder focus acquisition refused"
    within_game_deadline
    alive || ladder_focus_fail "game identity lost before focus acquisition"
    local before after
    before=$(focus_pid)
    {
        echo "sample_unix=$(date +%s)"
        echo "game_pid=$game_pid"
        echo "game_started_ticks=$game_started_ticks"
        echo "foreground_pid_before=$before"
        echo "continuous_focus_verified=false"
    } > "$D/focus-status.txt"
    if [ "${CAPTURE_NO_ACTIVATE:-0}" = 1 ]; then
        [ "$before" = "$game_pid" ] || ladder_focus_fail "game did not obtain foreground naturally; activation disabled"
    else
    # One bounded helper invocation, which also checks the owned main window
    # and exact PID/creation ticks. Even if already foreground, validate it.
    timeout 10s powershell -NoProfile -ExecutionPolicy Bypass -File "$(cygpath -w "$HERE/focus-window.ps1")" \
        -GamePid "$game_pid" -CaptureDir "$W" > "$D/focus-reacquire.txt" 2>&1 ||
        ladder_focus_fail "could not acquire owned game window (see focus-reacquire.txt)"
    fi
    within_game_deadline
    after=$(focus_pid)
    alive || ladder_focus_fail "game identity lost during focus acquisition"
    echo "foreground_pid_acquired=$after" >> "$D/focus-status.txt"
    [ "$after" = "$game_pid" ] || ladder_focus_fail "game window not foreground after acquisition"
    ladder_focus_since=$(date +%s%N)
    [[ "$ladder_focus_since" =~ ^[0-9]{19}$ ]] || ladder_focus_fail "invalid focus acquisition clock"
    # Do not admit the old, background world samples. Require two new
    # release samples after acquisition before starting the camera.
    ladder_worlds_before=$(worlds | wc -l)
    echo "focus_acquired_unix_ns=$ladder_focus_since" >> "$D/focus-status.txt"
}
ladder_focus_history() {
    # Reuse the existing 1 Hz memory sampler, without repeatedly activating
    # the game or starting a PowerShell process inside the measured window.
    # Ignore pre-acquisition rows; compare creation ticks as strings (AWK
    # floats cannot distinguish adjacent FILETIME ticks). A partial final
    # CSV row is not evidence. At measurement require a fresh valid sample.
    local require_recent=${1:-0} state
    [ -n "$ladder_focus_since" ] || ladder_focus_fail "ladder focus not acquired"
    state=$(awk -F, -v since="$ladder_focus_since" -v pid="$game_pid" -v ticks="$game_started_ticks" \
        -v now="$(date +%s)" -v recent="$require_recent" '
        { sub(/\r$/, "") }
        NR == 1 { header = ($1 == "unix_ns" && $2 == "pid" && $3 == "creation_ticks" && $14 == "foreground_pid"); next }
        header && NF == 14 && $1 ~ /^[0-9]+$/ && length($1) == 19 && $14 ~ /^[0-9]+$/ && ("x" $1) >= ("x" since) {
            if (("x" $2) != ("x" pid) || ("x" $3) != ("x" ticks) || ("x" $14) != ("x" pid)) lost = 1
            last = $1 / 1000000000
        }
        END { if (lost) print "lost"; else if (recent && (!last || now - last > 4 || last - now > 2)) print "missing"; else print "ok" }' \
        "$D/memory-series.csv" 2>/dev/null) || state=missing
    [ "$state" != lost ] || ladder_focus_fail "observed foreground or process identity loss after acquisition"
    if [ "$require_recent" = 1 ]; then
        [ "$state" = ok ] || ladder_focus_fail "no recent owned foreground sample"
    fi
}
ladder_focus_verify() {
    local phase=$1 after
    within_game_deadline
    ladder_focus_history "${2:-0}"
    alive || ladder_focus_fail "game identity lost at $phase"
    after=$(focus_pid)
    alive || ladder_focus_fail "game identity lost at $phase"
    printf 'foreground_pid_at_%s=%s\n' "$phase" "$after" >> "$D/focus-status.txt"
    [ "$after" = "$game_pid" ] || ladder_focus_fail "game window not foreground at $phase"
}
# END_FILE=<path>: the game is up for what another script takes from it (a recorded frame) and nothing is measured:
# the run ends as soon as that file is there, WORLD_TIMEOUT seconds at the latest.
if [ -n "${END_FILE:-}" ]; then
    until [ -f "$END_FILE" ]; do
        sleep 2
        within_game_deadline
        alive || [ $(( $(date +%s) - t0 )) -lt 20 ] || stop "the game is gone (crash?)"
        [ $(( $(date +%s) - t0 )) -lt "${WORLD_TIMEOUT:-270}" ] || stop "no END_FILE in time"
    done
    stop "END_FILE is there, nothing to measure"
fi
note=""
while :; do
    sleep 2
    within_game_deadline
    el=$(( $(date +%s) - t0 ))
    alive || [ $el -lt 20 ] || stop "the game is gone (crash?)"
    # The first world lines still stream (fuse-1127-2112 rose 20.6, 27.2,
    # 28.2 and pd-1127-2049 went on to 32-35 fps), so WORLD_SETTLE (6, some
    # 30 s) world lines pass first, then three in a row within 10%.
    if [ "${LIVE_LADDER:-0}" = 1 ]; then
        if [ -z "$ladder_focus_since" ] && [ -n "$(samples | head -1)" ] && [ -n "$game_pid" ]; then
            ladder_focus_acquire
        fi
        if [ -n "$ladder_focus_since" ]; then
            ladder_focus_history
            [ "$(worlds | tail -n +$((ladder_worlds_before + 1)) | gameplay_entered)" = world ] && break
        fi
    else
        world=$(worlds | gameplay_status)
        if [ "$world" = steady ]; then note=" (gameplay verified by recent draws)"; break; fi
    fi
    [ "$el" -lt "${WORLD_TIMEOUT:-270}" ] || stop "no verified gameplay (recent draws/frame below ${WORLD_DRAWS:-1000} or not steady); refusing measurement"
done
if [ "${LIVE_LADDER:-0}" = 1 ]; then
    # Record the verified world boundary before camera activation or focus
    # checks can hide a slow frame. Keep the settled window independently.
    date +%s%N > "$D/gameplay-start-ns"
    ladder_focus_verify camera_start
    if [ "${DIAGNOSTIC_MOVE:-0}" = 1 ]; then
        owned=$(owned_query) || stop "movement baseline process identity missing"
        move_shot="\$p=$owned | Where-Object MainWindowHandle -ne 0 | Select-Object -First 1; if (\$p) { Add-Type -AssemblyName System.Drawing; Add-Type -Namespace S -Name W -MemberDefinition '[DllImport(\"user32.dll\")] public static extern bool PrintWindow(IntPtr h, IntPtr d, uint f); [DllImport(\"user32.dll\")] public static extern bool GetWindowRect(IntPtr h, out RECT r); public struct RECT { public int L, T, R, B; }'; \$r=New-Object S.W+RECT; [void][S.W]::GetWindowRect(\$p.MainWindowHandle,[ref]\$r); \$i=New-Object System.Drawing.Bitmap (\$r.R-\$r.L),(\$r.B-\$r.T); \$g=[System.Drawing.Graphics]::FromImage(\$i); \$d=\$g.GetHdc(); \$ok=[S.W]::PrintWindow(\$p.MainWindowHandle,\$d,2); \$g.ReleaseHdc(\$d); if (!\$ok -or \$p.HasExited -or \$p.StartTime.ToUniversalTime().Ticks -ne $game_started_ticks) { exit }; \$i.Save('$W\movement-before.tmp',[System.Drawing.Imaging.ImageFormat]::Png); [System.IO.File]::Move('$W\movement-before.tmp','$W\movement-before.png') }"
        if [ "$SESSION" = 0 ]; then
            printf '%s\r\n' "$move_shot" > "$D/movement-before.ps1"
            printf '@echo off\r\npowershell -NoProfile -ExecutionPolicy Bypass -File "%s\\movement-before.ps1" >nul 2>&1\r\n' "$W" > "$D/movement-before.cmd"
            desk movement-before "$D/movement-before.cmd" || stop "movement baseline screenshot launch failed"
        else
            powershell -NoProfile -Command "$move_shot" >/dev/null 2>&1
        fi
        baseline_deadline=$(( $(date +%s) + 10 ))
        until [ -s "$D/movement-before.png" ]; do
            within_game_deadline
            alive || stop "game exited before movement baseline screenshot"
            [ "$(date +%s)" -lt "$baseline_deadline" ] || stop "movement baseline screenshot missing"
            sleep 1
        done
        ladder_focus_verify camera_start
        [ "$(worlds | gameplay_retained)" = world ] || stop "world lost before movement trigger"
    fi
    # The game process itself acknowledges input activation. This is a fresh
    # run directory; no previous trigger can admit an unrelated process.
    printf '%s\n' "$game_pid" > "$D/camera.trigger"
    camera_deadline=$(( $(date +%s) + 15 ))
    until grep -q 'capture camera trigger activated' "$L"; do
        within_game_deadline
        alive || stop "game exited before camera acknowledgement"
        ladder_focus_history
        [ "$(date +%s)" -lt "$camera_deadline" ] || stop "camera activation not acknowledged"
        sleep 1
    done
    ladder_focus_verify camera_ack
    camera_at=$(date +%s)
    printf '%s\n' "$camera_at" > "$D/camera-start-unix"
    echo "$name: world verified, camera activated; settling rotating gameplay for ${CAMERA_SETTLE:-30}s"
    while [ "$(date +%s)" -lt "$((camera_at + ${CAMERA_SETTLE:-30}))" ]; do
        within_game_deadline
        alive || stop "game exited during rotating-gameplay settle"
        ladder_focus_history
        [ "$(worlds | gameplay_retained)" = world ] || stop "world lost during camera settle"
        sleep 2
    done
    note=" (world verified; camera acknowledged; ${CAMERA_SETTLE:-30}s rotating settle)"
fi
# AT=<s>: the measure starts no earlier than that many seconds after the game
# started (the runs at ~240 s were 4-5 ms faster than those at ~120 s, the same
# build: pd-1127-2049 against lt-capped-1127-2126).
while [ $(( $(date +%s) - t0 )) -lt "${AT:-0}" ]; do within_game_deadline; alive || stop "the game is gone (crash?)"; sleep 2; done
# The player can return to the menu during AT's delay. Never measure such a
# window merely because gameplay was seen earlier in this process.
if [ "${LIVE_LADDER:-0}" = 1 ]; then
    [ "$(worlds | gameplay_retained)" = world ] || stop "recent gameplay draws were not verified immediately before measurement"
    ladder_focus_verify before_fps_gate 1
else
    [ "$(worlds | gameplay_recent)" = world ] || stop "recent gameplay draws were not verified immediately before measurement"
fi
if [ -n "${GAME_MAX_S:-}" ] && [ $(( $(date +%s) - t0 + MEASURE + 8 )) -ge "$GAME_MAX_S" ]; then
    stop "insufficient time for complete measurement before game deadline (${GAME_MAX_S}s)"
fi
fps=$(samples | tail -3 | sort -n | sed -n 2p)
awk -v f="${fps:-0}" -v m="${MIN_FPS:-5}" 'BEGIN {exit !(f < m)}' && stop "median ${fps:-0} fps (under ${MIN_FPS:-5})"
# Verify a single focus sample before opening the window. This is NOT proof
# that the window remains focused throughout the measured interval. A desktop
# session may have stolen focus after the previous gameplay check.
alive || stop "the verified game process exited before the measurement"
if [ "${LIVE_LADDER:-0}" = 1 ]; then
    ladder_focus_verify window 1
    [ $(( $(date +%s) - t0 + MEASURE + 8 )) -lt "$GAME_MAX_S" ] ||
        stop "insufficient time for complete measurement before game deadline (${GAME_MAX_S}s)"
else
focused_before=$(focus_pid)
{
    echo "sample_unix=$(date +%s)"
    echo "game_pid=$game_pid"
    echo "foreground_pid_before=$focused_before"
    echo "continuous_focus_verified=false"
} > "$D/focus-status.txt"
if [ "${CAPTURE_NO_ACTIVATE:-0}" != 1 ] && [ "$focused_before" != "$game_pid" ]; then
    # One non-invasive activation attempt; never start an unrelated process.
    powershell -NoProfile -Command "(New-Object -ComObject WScript.Shell).AppActivate([int]$game_pid)" >/dev/null 2>&1 || true
    sleep 1
fi
focused_after=$(focus_pid)
if [ "${CAPTURE_NO_ACTIVATE:-0}" != 1 ] && [ "$focused_after" != "$game_pid" ]; then
    # A simple COM AppActivate is insufficient on some Windows builds when
    # the operator's browser stays foreground. Reacquire only the capture's
    # verified runner PID; always re-check GetForegroundWindow afterwards.
    powershell -NoProfile -ExecutionPolicy Bypass -File "$(cygpath -w "$HERE/focus-window.ps1")" \
        -GamePid "$game_pid" -CaptureDir "$W" > "$D/focus-reacquire.txt" 2>&1 || true
    focused_after=$(focus_pid)
fi
echo "foreground_pid_at_window=$focused_after" >> "$D/focus-status.txt"
[ "$focused_after" = "$game_pid" ] || stop "game window not foreground at measurement start (see focus-status.txt)"
fi
from=$(date +%s)
echo "$from $((from + MEASURE))" > "$D/window"
# ETW_HARDFAULT is a short trace of sampled CPU, wait stacks, per-process hard
# faults and DXGI presents; CpuGpu additionally records GPU scheduler events.
# It must not cancel WPR sessions belonging to someone else, and an unprivileged
# shell records the explicit reason for skipping it instead of a silent failure.
# The final ETW_SECONDS of the window are sampled to bound trace size. Starting
# a trace inside the window itself can disturb frames, so log its actual times.
etw_requested=0
etw_after=0
if [ "${ETW_HARDFAULT:-0}" != 0 ]; then
    etw_requested=1
    etw_mode=Cpu
    [ "${ETW_HARDFAULT}" = CpuGpu ] && etw_mode=CpuGpu
    etw_seconds=${ETW_SECONDS:-20}
    etw_after=$((MEASURE > etw_seconds ? MEASURE - etw_seconds : 0))
    printf 'requested=%s\nwindow_start_unix=%s\nwindow_end_unix=%s\nplanned_offset_s=%s\n' "$etw_mode" "$from" "$((from + MEASURE))" "$etw_after" > "$ETW_STATUS"
fi
etw_start() {
    [ "$etw_requested" = 1 ] || return 0
    etw_requested=0
    local elevated profile
    elevated=$(powershell -NoProfile -Command '([Security.Principal.WindowsPrincipal] [Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)' 2>/dev/null | tr -d '\r')
    if [ "$elevated" != True ]; then
        echo 'result=SKIPPED_NOT_ELEVATED; WPR requires Administrator (0xc5585011)' >> "$ETW_STATUS"
        return 0
    fi
    if [ -z "$game_pid" ]; then
        echo 'result=SKIPPED_NO_GAME_PID; cannot associate ETW with this capture' >> "$ETW_STATUS"
        return 0
    fi
    # Windows Performance Recorder owns a machine-wide session. Refuse to
    # start (or later stop) a trace if it cannot be proved that none is active.
    # Never assume a successful -start implies the existing session was ours.
    local before
    before=$(wpr -status 2>&1)
    printf '%s\n' "$before" > "$D/etw-before-status.log"
    if [[ "$before" != *'WPR is not recording'* ]]; then
        echo 'result=SKIPPED_WPR_BUSY_OR_UNKNOWN; see etw-before-status.log; no existing trace touched' >> "$ETW_STATUS"
        return 0
    fi
    echo "start_requested_unix=$(date +%s)" >> "$ETW_STATUS"
    profile="$(cygpath -w "$HERE/cpu-hardfault.wprp")!$etw_mode"
    if wpr -start "$profile" -filemode > "$D/etw-start.log" 2>&1; then
        ETW_STARTED=1
        echo "result=started; start_finished_unix=$(date +%s)" >> "$ETW_STATUS"
    else
        echo 'result=START_FAILED; see etw-start.log; do not stop/cancel another WPR session' >> "$ETW_STATUS"
    fi
}
n=$(( MEASURE > 5 ? MEASURE - 3 : MEASURE ))
nvidia-smi dmon -s putc -c $n > "$D/gpu.txt" 2>&1 &
typeperf "\Memory\Pages Input/sec" "\Memory\Available MBytes" "\Memory\Committed Bytes" -si 1 -sc $n > "$D/paging.csv" 2>&1 &
# PROFILE=1: wpr with the profile beside this script (cpu.wprp: kernel buffers large enough
# not to drop). A shell that is elevated already (ssh, Session 0) runs wpr itself: there
# `Start-Process -Verb RunAs` shows no prompt and `timeout` fails for want of a console, so
# the trace was never stopped (prof-base-1128-0011: 2 min, 3.8 million events dropped, no
# cpu.etl). The stop runs whatever the start or the wait did.
if [ "${PROFILE:-0}" = 1 ]; then
    P="$(cygpath -w "$HERE/cpu.wprp")!Cpu"
    if net session >/dev/null 2>&1; then
        ( wpr -cancel >/dev/null 2>&1; wpr -start "$P" -filemode >/dev/null 2>&1; sleep 15; wpr -stop "$W\\cpu.etl" >/dev/null 2>&1 ) &
    else
        powershell -NoProfile -Command "Start-Process cmd.exe -Verb RunAs -ArgumentList '/c \"wpr -cancel >nul 2>&1 & wpr -start $P -filemode >nul 2>&1 & ping -n 16 127.0.0.1 >nul & wpr -stop $W\cpu.etl >nul 2>&1\"'" 2>/dev/null &
    fi
fi
# A build during the measure (another session's) takes cores from the
# game: the run is marked, not hidden.
built=""
while [ $(date +%s) -lt $((from + MEASURE + 1)) ]; do
    within_game_deadline
    alive || stop "game exited during measurement (window incomplete)"
    if [ "${LIVE_LADDER:-0}" = 1 ]; then
        ladder_focus_history 1
        [ "$(worlds | gameplay_retained)" = world ] || stop "world lost during ladder measurement"
    fi
    [ "$etw_requested" = 1 ] && [ "$(date +%s)" -ge "$((from + etw_after))" ] && etw_start
    [ -z "$built" ] && tasklist | grep -qiE "^(rustc|link)\.exe" && built=" (a build ran during the measure)"
    if [ "${LIVE_LADDER:-0}" = 1 ] && [ "${LAB:-}" != ab ] && [ -n "$built" ]; then
        stop "a build ran during the ladder window; refusing comparison"
    fi
    sleep 2
done
if [ "$ETW_STARTED" = 1 ]; then etw_stop || true; fi
# Keep the final picture and memory sample tied to the same process as the
# completed frame window, not another process at the runner's reused path.
alive || stop "game exited at the measurement boundary (window incomplete)"
if [ "${LIVE_LADDER:-0}" = 1 ]; then
    ladder_focus_history 1
    date +%s%N > "$D/gameplay-required-end-ns"
    # Frame timing is emitted in batches. Allow the last gameplay interval
    # to be published before PrintWindow can stall the title. The offline
    # receipt verifies actual QPC coverage, not merely a new log line.
    last_anchor=$(grep 'frame qpc utc anchor:' "$L" | tail -1)
    flush_until=$(( $(date +%s) + 6 ))
    while [ "$(date +%s)" -lt "$flush_until" ]; do
        within_game_deadline
        alive || stop "game exited before final gameplay timing batch"
        ladder_focus_history
        [ "$(worlds | gameplay_retained)" = world ] || stop "world lost before final gameplay timing batch"
        [ "$(grep 'frame qpc utc anchor:' "$L" | tail -1)" = "$last_anchor" ] || break
        sleep 1
    done
    date +%s%N > "$D/gameplay-before-inspection-ns"
fi
owned=$(owned_query) || stop "game identity missing for final measurements"
# The picture of the game's window and the memory counters come after the measure: a copy
# taken inside the window stalls the present for a second or more and spoils the frame times.
# The window alone is copied (PrintWindow, full content), never the screen: the desktop may hold
# what is nobody's business, and the game may stand behind another window.
shot="\$p=$owned | Where-Object MainWindowHandle -ne 0 | Select-Object -First 1; if (\$p) { Add-Type -AssemblyName System.Drawing; Add-Type -Namespace S -Name W -MemberDefinition '[DllImport(\"user32.dll\")] public static extern bool PrintWindow(IntPtr h, IntPtr d, uint f); [DllImport(\"user32.dll\")] public static extern bool GetWindowRect(IntPtr h, out RECT r); public struct RECT { public int L, T, R, B; }'; \$r=New-Object S.W+RECT; [void][S.W]::GetWindowRect(\$p.MainWindowHandle,[ref]\$r); \$i=New-Object System.Drawing.Bitmap (\$r.R-\$r.L),(\$r.B-\$r.T); \$g=[System.Drawing.Graphics]::FromImage(\$i); \$d=\$g.GetHdc(); [void][S.W]::PrintWindow(\$p.MainWindowHandle,\$d,2); \$g.ReleaseHdc(\$d); if (\$p.HasExited -or \$p.StartTime.ToUniversalTime().Ticks -ne $game_started_ticks) { exit }; \$i.Save('$W\screen.png') }"
if [ "$SESSION" = 0 ]; then
    # (Session 0 has no screen to copy from; the picture comes during the rest of the measure.)
    printf '%s\r\n' "$shot" > "$D/shot.ps1"
    printf '@echo off\r\npowershell -NoProfile -ExecutionPolicy Bypass -File "%s\\shot.ps1" >nul 2>&1\r\n' "$W" > "$D/shot.cmd"
    desk shot "$D/shot.cmd"
else
    powershell -NoProfile -Command "$shot" >/dev/null 2>&1
fi
# What the game holds: RAM (working set, commit) and the card's memory
# (dedicated: VRAM; shared: PC memory the card maps).
powershell -NoProfile -Command "\$p=$owned | Select-Object -First 1; if (\$p) { \$g=(Get-Counter \"\GPU Process Memory(pid_\$(\$p.Id)_*)\Dedicated Usage\",\"\GPU Process Memory(pid_\$(\$p.Id)_*)\Shared Usage\" -ErrorAction SilentlyContinue).CounterSamples; \$d=(\$g | Where-Object Path -like '*dedicated*' | Measure-Object CookedValue -Sum).Sum; \$s=(\$g | Where-Object Path -like '*shared*' | Measure-Object CookedValue -Sum).Sum; \$w=(Get-CimInstance Win32_PerfFormattedData_PerfProc_Process -Filter \"IDProcess=\$(\$p.Id)\").WorkingSetPrivate; if (-not \$p.HasExited -and \$p.StartTime.ToUniversalTime().Ticks -eq $game_started_ticks) { 'ws {0} commit {1} vram {2} shared {3} private {4}' -f \$p.WorkingSet64,\$p.PrivateMemorySize64,\$d,\$s,\$w } }" > "$D/mem.txt" 2>/dev/null
alive || stop "game exited before the final memory sample could be validated"
[ "$L" = "$D/game.log" ] || cp "$L" "$D/game.log"
kill_mine
# The ordinary wait also includes the deadline subshell: cancel it before
# waiting for GPU counters and other capture helpers to finish.
stop_watchdog
stop_early_telemetry
wait
copy_flights
# The elevated wpr is not ours to wait for: its trace lands some seconds on.
if [ "${PROFILE:-0}" = 1 ]; then
    for _ in $(seq 60); do [ -f "$D/cpu.etl" ] && break; sleep 1; done
    # Written for some seconds more (a GB, with pauses longer than a size
    # check's): done once wpr has exited.
    for _ in $(seq 120); do tasklist | grep -qi "^wpr.exe" || break; sleep 2; done
fi
# Process Lasso emptied the game's working set in the middle of every long run of 28-29/11 (SmartTrim, 18.8 GB
# to 1.7) and lowered its priority whenever its window was behind another (ProBalance): such a run is marked.
tasklist | grep -qi "^ProcessGovernor" && note="$note (Process Lasso was running: check its log for victory.exe)"
note="$note$built"
[ -n "$note" ] && echo "$name: measured$note"
if [ "${FRAME_DIAGNOSE:-0}" = 1 ]; then
    # Offline outputs are under $D/frame_diagnose, never in the source tree;
    # Generate before report.py so both summaries use identical frame membership.
    # No per-frame file I/O enters the game.
    if ! python -B -I "$HERE/frame_diagnose.py" "$D"; then
        echo "$name: FRAME_DIAGNOSE failed (inspect game.log; the capture was preserved)"
    fi
fi
# A build without VICTORY_REPLACE_PACK_DIR leaves ray tracing walks with no structure: its numbers are not the player's.
grep -q 'holds no replacement programs' "$D/game.log" 2>/dev/null &&
    echo "$name: this exe holds NO replacement programs (built without VICTORY_REPLACE_PACK_DIR)"
python -B -I "$HERE/report.py" "$D"
# The error ledger (outside the repo): <run>/errors.json and an "Erros"
# section at the end of report.md. VICTORY_ERROS_TOOL names another copy;
# a missing tool is skipped quietly, a slow or failing one never fails the run.
ERROS_TOOL="${VICTORY_ERROS_TOOL:-D:/VIctory-data/tools/erros/erros.py}"
if [ -f "$ERROS_TOOL" ]; then
    timeout 300 python -B -I "$ERROS_TOOL" "$D" --no-html --append-report >/dev/null 2>&1 || true
fi
exit
}
