#!/bin/bash
# One measured run: the game starts with A pressed through the start
# screen, and as soon as the world's frame rate holds still (after the load
# dip, some 70-85 s in) MEASURE seconds (20) are measured: frame times, the
# layer's lines, the GPU's and the PC's counters, a screenshot. Then the game
# is closed and report.py prints one line (p50/p95/p99). About 105 s a run.
# KEYS_UNTIL (120): seconds A is pressed through; KEYS: the whole VICTORY_KEYS script instead.
# Opt-in, each costing time or frames: TIMING=lists (the card's time per host
# list, two stamps a list, VICTORY_GPU_TIMING_LISTS), TIMING=lite (per command,
# short names, VICTORY_GPU_TIMING_LITE), TIMING=1 (the card timed per command,
# the whole run), PROFILE=1 (a CPU profile, wpr), TIMELINE=1 (3 frames at
# 85 s). FRAME_DIAGNOSE=1: QPC boundaries per release frame, analyzed offline.
# ETW_HARDFAULT=1|CpuGpu: short, opt-in, elevated hard-fault/CPU/DXGI trace in the
# end of the measured window; ETW_SECONDS=20 bounds duration and memory pressure.
# MIN_FPS (5): a run whose world stays under it is stopped.
# RELEASE=1: the release build players run, with only its frame lines
# (`VICTORY_FRAME_TIMES`), not the diagnostics build.
# Usage: [RELEASE=1] [QUICK=1] [PANEL=1] [TIMING=1|lite|lists] [PROFILE=1] [TIMELINE=1] [MEASURE=20] capture.sh <name> [VAR=value ...]
# PANEL=1: measure the player's saved launcher choices (panel.ps1 -Print).
# Explicit VAR=value arguments still win; without PANEL, old captures are unchanged.
# The whole script is read before it runs (the braces): a checkout
# edited or rebuilt while a run waits does not change that run.
{
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
name=${1:-run}; shift || true
D=/d/VIctory-data/profile/$name-$(date +%m%d-%H%M); mkdir -p "$D"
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
KEYS="${KEYS:-$(for t in $(seq 5 5 ${KEYS_UNTIL:-120}); do printf "%d-%d:Enter," $t $((t+3)); done | sed 's/,$//')}"
# Preserve the exact scripted camera/input path beside the measured window:
# a screenshot alone cannot prove that the same camera motion was requested.
printf '%s\n' "$KEYS" > "$D/scripted-keys.txt"
# One game at a time on this PC: wait for another run (another
# session's or worktree's) to end rather than closing it. The lock keeps
# two waiting runs from starting together.
# The exe is checked and copied now, when the run is asked for: the run
# measures this build even if the checkout is rebuilt while it waits for
# the lock (Play-VIctory.cmd runs VICTORY_RUNNER).
# The build Cargo made: CARGO_TARGET_DIR when it is set (worktrees share one).
T=$(cygpath -u "${CARGO_TARGET_DIR:-$HERE/../../target}")
newer=$(cd "$HERE/../.." && find crates -name '*.rs' -newer "$T/$BUILD/victory.exe" | head -1)
if [ -n "$newer" ]; then
    echo "$name: NOT RUN, $T/$BUILD/victory.exe is older than $newer (rebuild it)"
    exit 2
fi
cp "$T/$BUILD/victory.exe" "$D/" || { echo "$name: NOT RUN, no $T/$BUILD/victory.exe"; exit 2; }
cp "$T/$BUILD/victory.pdb" "$D/" 2>/dev/null
sha256sum "$D/victory.exe" > "$D/binary-sha256.txt"
printf 'profile=%s\npanel=%s\nmeasure_seconds=%s\nstart_after_seconds=%s\n' \
    "$BUILD" "${PANEL:-0}" "$MEASURE" "${AT:-0}" > "$D/capture-mode.txt"
LOCK=/d/VIctory-data/capture.lock
# The holder's shell id is kept beside the lock: a lock whose holder is
# gone was left by a run that was killed. A long run's lock is not taken.
# First asked, first run: each waiting run leaves a ticket (its time and
# shell id); only the oldest live ticket may take the lock.
Q=/d/VIctory-data/capture.queue; mkdir -p "$Q"
me="$(date +%s%N)-$$"; : > "$Q/$me"
LOCKED=0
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
    st /create /f /tn "$tn" /sc once /st 00:00 /it /tr "cmd /c $(cygpath -w "$2")" && st /run /tn "$tn"
}
cleanup() {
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
powershell -NoProfile -Command "Get-Process victory -ErrorAction SilentlyContinue | Where-Object Path -like 'D:\VIctory-data\profile\*' | Stop-Process -Force" >/dev/null 2>&1
while tasklist | grep -qi "victory.exe"; do sleep 5; done
# SAVE_FROM=<folder> SAVE_TO=<folder>: the run starts from a copy of that save. Copied here, under
# the lock: runs that did it while they waited wiped each other's copy and did not run (ntm0 and
# ntm2 of 30/11).
if [ -n "${SAVE_FROM:-}" ]; then
    for _ in $(seq 15); do rm -rf "${SAVE_TO:?}" 2>/dev/null && break; sleep 2; done
    mkdir -p "$SAVE_TO" && cp -r "$SAVE_FROM"/. "$SAVE_TO"/ && diff -rq "$SAVE_FROM" "$SAVE_TO" >/dev/null ||
        { echo "$name: NOT RUN, the save was not copied"; exit 3; }
fi
# A build running beside the game slows it: wait for the PC to be quiet
# (1 minute at most, then measured anyway and said; agents build all the time).
for _ in $(seq 12); do tasklist | grep -qiE "^(rustc|cargo|link)\.exe" || break; sleep 5; done
tasklist | grep -qiE "^(rustc|cargo|link)\.exe" && echo "$name: a build was running during the run"
# The game runs from one path for every run (the copy made when the run was asked
# for, copied there now, under the lock): the driver keeps its compiled shaders per
# program path, so a fresh path each run measured a cold driver cache, the driver's
# compiler threads taking ~0.75 of a core through the measure (prof2-1128-0019).
# FRESH_PATH=1 runs the copy in $W as before (a cold driver cache on purpose).
R=/d/VIctory-data/profile/runner; RW='D:\VIctory-data\profile\runner'
if [ "${FRESH_PATH:-0}" = 1 ]; then RW=$W; else mkdir -p "$R" && cp "$D/victory.exe" "$R/victory.exe"; fi
# A scrolling log window covers the game in screenshots and adds unrelated
# changes to a screen recording. Keep the file log, with no window by default.
log_window=${VICTORY_LOG_WINDOW:-0}
for a in "$@"; do case $a in VICTORY_LOG_WINDOW=*) log_window=${a#*=};; esac; done
extra=(VICTORY_RUNNER="$RW\victory.exe" VICTORY_LOG_WINDOW="$log_window")
# This run's game: the copy it runs. Another session's game (a replay, a run
# of its own) is neither stopped nor measured.
mine="Get-Process victory -ErrorAction SilentlyContinue | Where-Object Path -eq '$RW\victory.exe'"
kill_mine() { powershell -NoProfile -Command "$mine | Stop-Process -Force" >/dev/null 2>&1; }
# The runner's process PATH is the identity check. Record its PID at first
# observation; never infer a flight dump's owner from the newest file alone.
game_pid=""
alive() {
    local found
    found=$(powershell -NoProfile -Command "$mine | Select-Object -First 1 -ExpandProperty Id" 2>/dev/null | tr -d '\r\n')
    [[ "$found" =~ ^[0-9]+$ ]] || return 1
    if [ -z "$game_pid" ]; then
        game_pid="$found"
        printf '%s\n' "$game_pid" > "$D/game.pid"
    fi
    [ "$found" = "$game_pid" ]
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
    elif ! python -I "$HERE/frame_diagnose.py" "$(cygpath -w "$D")" \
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
[ "$fda" != 0 ] && extra+=(VICTORY_FLIGHT_DUMP_AT="$fda")
run=".\Play-VIctory.cmd diag"
if [ $BUILD = release ] || [ $BUILD = quick ]; then
    extra+=(VICTORY_FRAME_TIMES=1 "VICTORY_LOG=${CAPTURE_LOG:-warn,victory_gpu::frames=info}" "VICTORY_LOG_FILE=$(cygpath -w "$L")")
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
key=$( { sha256sum "$D/victory.exe" | cut -c1-64; printf '%s\n' "$@" | LC_ALL=C sort; } | sha256sum | cut -c1-64)
if [ "${PRELOAD:-auto}" = 1 ] || { [ "${PRELOAD:-auto}" = auto ] && [ "$key" != "$(cat "$PS" 2>/dev/null)" ]; }; then
    p0=$(date +%s)
    if [ "$SESSION" = 0 ]; then
        # session 0 has no desktop: the preload runs as a task on it, like the game,
        # and writes its exit code to a file this shell waits for (15 minutes at most).
        rm -f "$D/preload.done"
        {
            printf '@echo off\r\ncd /d "%s"\r\n' "$(cygpath -w "$HERE/../..")"
            for v in "$@" "${extra[@]}" VICTORY_PRELOAD_ONLY=1; do printf 'set "%s"\r\n' "$v"; done
            printf 'call %s >nul 2>&1\r\necho %%errorlevel%% > "%s"\r\n' "$run" "$(cygpath -w "$D/preload.done")"
        } > "$D/preload.cmd"
        if desk preload "$D/preload.cmd"; then
            while [ ! -s "$D/preload.done" ] && [ $(( $(date +%s) - p0 )) -lt 900 ]; do sleep 5; done
        fi
        if [ "$(tr -dc 0-9 < "$D/preload.done" 2>/dev/null)" = 0 ]; then
            echo "$key" > "$PS"
            echo "$name: preloaded on the desktop in $(( $(date +%s) - p0 )) s"
        else
            echo "$name: the preload on the desktop failed or timed out after $(( $(date +%s) - p0 )) s (see last-preload.log); measured anyway"
        fi
    else
        if ( cd "$HERE/../.." && env "$@" "${extra[@]}" VICTORY_PRELOAD_ONLY=1 cmd //c "$run" >/dev/null 2>&1 ); then
            echo "$key" > "$PS"
            echo "$name: preloaded in $(( $(date +%s) - p0 )) s"
        else
            echo "$name: the preload failed after $(( $(date +%s) - p0 )) s (see last-preload.log); measured anyway"
        fi
    fi
fi
# The preload above is this script's (PRELOAD=0 never): the launcher's own one at the start is not wanted.
extra+=(VICTORY_PRELOAD_AUTO=0)
# Memory is cleaned before the game starts (scripts/clean-memory.ps1: the
# runner's leftovers ended, working sets trimmed, the modified list written and
# the low-priority standby purged). base-a-1128-1329, right after a 656 s
# preload, paged hard (10,371 pages read a second against 1,380 in live-main,
# 1.1 to 2.0 GiB free, an 8.7 s streaming freeze, p95 60.5 ms); base-b of the
# same exe right after it measured p95 46.1. CLEAN=0 leaves memory alone.
settle0=$(date +%s)
if [ "${CLEAN:-1}" != 0 ]; then
    powershell -NoProfile -ExecutionPolicy Bypass -File "$(cygpath -w "$HERE/../clean-memory.ps1")" -Runner "$(cygpath -w "$R/victory.exe")" 2>/dev/null | tr -d '\r' | sed "s/^/$name: /"
fi
powershell -NoProfile -Command "\$c=(Get-Counter '\Memory\Available MBytes','\Memory\Committed Bytes','\Memory\Commit Limit','\Memory\Standby Cache Normal Priority Bytes','\Memory\Standby Cache Reserve Bytes').CounterSamples; 'memory at the start: {0:N1} GB available, {1:N1} of {2:N1} GB committed, {3:N1} GB standby (settled in $(( $(date +%s) - settle0 )) s)' -f (\$c[0].CookedValue/1024), (\$c[1].CookedValue/1GB), (\$c[2].CookedValue/1GB), ((\$c[3].CookedValue+\$c[4].CookedValue)/1GB)" 2>/dev/null | tr -d '\r' | tee "$D/memstart.txt" | sed "s/^/$name: /"
t0=$(date +%s)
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
# Steady: where the lines say draws a frame, the world is the first line with
# WORLD_DRAWS (1000) or more (the loading screen draws a handful), and two
# lines in a row there within 15% of each other are steady: some 10 s after
# the world shows instead of up to 240 s. Lines without draws: after the
# world's load dip (a sample under 5 fps), three samples in a row within 15%
# of each other. Under MIN_FPS there: stopped. No dip by 240 s, or not
# steady by 270 s: measured anyway, and said.
note=""
while :; do
    sleep 2
    el=$(( $(date +%s) - t0 ))
    alive || [ $el -lt 20 ] || stop "the game is gone (crash?)"
    # The first world lines still stream (fuse-1127-2112 rose 20.6, 27.2,
    # 28.2 and pd-1127-2049 went on to 32-35 fps), so WORLD_SETTLE (6, some
    # 30 s) world lines pass first, then three in a row within 10%.
    world=$(worlds | awk -v w="${WORLD_DRAWS:-1000}" -v s="${WORLD_SETTLE:-6}" '{ if ($2 < 0) {none = 1; exit} if ($2 >= w) a[++n] = $1 }
        END { if (none) {print "none"; exit} if (n < s || n < 3) {print "wait"; exit}
              lo = a[n]; hi = a[n]; for (i = n - 2; i < n; i++) { if (a[i] < lo) lo = a[i]; if (a[i] > hi) hi = a[i] }
              print (hi <= lo * 1.10 ? "steady " a[n] : "wait") }')
    case "$world" in steady*) note=" (world by its draws)"; break ;; wait) [ $el -lt 270 ] && continue ;; esac
    state=$(samples | awk 'BEGIN {d = 0} { if (!d && $1 < 5) {d = 1; n = 0; next} if (d) a[++n] = $1 }
        END { if (!d) {print "nodip"; exit} if (n < 3) {print "wait"; exit}
              x = a[n]; y = a[n-1]; z = a[n-2]; lo = x; hi = x
              if (y < lo) lo = y; if (z < lo) lo = z; if (y > hi) hi = y; if (z > hi) hi = z
              print (hi <= lo * 1.15 ? "steady " x : "wait") }')
    case "$state" in
        steady*) break ;;
        # (120 s measured the loading screen once, its own 30 fps, with
        # builds beside the game: leave1-1127-1952. 240 s now.)
        nodip) [ $el -ge 240 ] && { note=" (no load dip seen)"; break; } ;;
        *) [ $el -ge 270 ] && { note=" (never steady)"; break; } ;;
    esac
done
# AT=<s>: the measure starts no earlier than that many seconds after the game
# started (the runs at ~240 s were 4-5 ms faster than those at ~120 s, the same
# build: pd-1127-2049 against lt-capped-1127-2126).
while [ $(( $(date +%s) - t0 )) -lt "${AT:-0}" ]; do alive || stop "the game is gone (crash?)"; sleep 2; done
fps=$(samples | tail -3 | sort -n | sed -n 2p)
awk -v f="${fps:-0}" -v m="${MIN_FPS:-5}" 'BEGIN {exit !(f < m)}' && stop "median ${fps:-0} fps (under ${MIN_FPS:-5})"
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
    [ "$etw_requested" = 1 ] && [ "$(date +%s)" -ge "$((from + etw_after))" ] && etw_start
    [ -z "$built" ] && tasklist | grep -qiE "^(rustc|link)\.exe" && built=" (a build ran during the measure)"
    sleep 2
done
if [ "$ETW_STARTED" = 1 ]; then etw_stop || true; fi
# The picture of the game's window and the memory counters come after the measure: a copy
# taken inside the window stalls the present for a second or more and spoils the frame times.
# The window alone is copied (PrintWindow, full content), never the screen: the desktop may hold
# what is nobody's business, and the game may stand behind another window.
shot="\$p=$mine | Where-Object MainWindowHandle -ne 0 | Select-Object -First 1; if (\$p) { Add-Type -AssemblyName System.Drawing; Add-Type -Namespace S -Name W -MemberDefinition '[DllImport(\"user32.dll\")] public static extern bool PrintWindow(IntPtr h, IntPtr d, uint f); [DllImport(\"user32.dll\")] public static extern bool GetWindowRect(IntPtr h, out RECT r); public struct RECT { public int L, T, R, B; }'; \$r=New-Object S.W+RECT; [void][S.W]::GetWindowRect(\$p.MainWindowHandle,[ref]\$r); \$i=New-Object System.Drawing.Bitmap (\$r.R-\$r.L),(\$r.B-\$r.T); \$g=[System.Drawing.Graphics]::FromImage(\$i); \$d=\$g.GetHdc(); [void][S.W]::PrintWindow(\$p.MainWindowHandle,\$d,2); \$g.ReleaseHdc(\$d); \$i.Save('$W\screen.png') }"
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
powershell -NoProfile -Command "\$p=$mine | Select-Object -First 1; if (\$p) { \$g=(Get-Counter \"\GPU Process Memory(pid_\$(\$p.Id)_*)\Dedicated Usage\",\"\GPU Process Memory(pid_\$(\$p.Id)_*)\Shared Usage\" -ErrorAction SilentlyContinue).CounterSamples; \$d=(\$g | Where-Object Path -like '*dedicated*' | Measure-Object CookedValue -Sum).Sum; \$s=(\$g | Where-Object Path -like '*shared*' | Measure-Object CookedValue -Sum).Sum; \$w=(Get-CimInstance Win32_PerfFormattedData_PerfProc_Process -Filter \"IDProcess=\$(\$p.Id)\").WorkingSetPrivate; 'ws {0} commit {1} vram {2} shared {3} private {4}' -f \$p.WorkingSet64,\$p.PrivateMemorySize64,\$d,\$s,\$w }" > "$D/mem.txt" 2>/dev/null
[ "$L" = "$D/game.log" ] || cp "$L" "$D/game.log"
kill_mine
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
    if ! python -I "$HERE/frame_diagnose.py" "$D"; then
        echo "$name: FRAME_DIAGNOSE failed (inspect game.log; the capture was preserved)"
    fi
fi
python -I "$HERE/report.py" "$D"
# The error ledger (outside the repo): <run>/errors.json and an "Erros"
# section at the end of report.md. VICTORY_ERROS_TOOL names another copy;
# a missing tool is skipped quietly, a slow or failing one never fails the run.
ERROS_TOOL="${VICTORY_ERROS_TOOL:-D:/VIctory-data/tools/erros/erros.py}"
if [ -f "$ERROS_TOOL" ]; then
    timeout 300 python -I "$ERROS_TOOL" "$D" --no-html --append-report >/dev/null 2>&1 || true
fi
exit
}
