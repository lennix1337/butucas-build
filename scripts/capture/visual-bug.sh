#!/bin/bash
# A visual bug (speckle on faces, a wrong colour on an arm, a black view) from
# a played frame to the pass that makes it, with the frame recorder and
# `victory replay` (docs/replay.md, "A recipe for visual bugs"). The game is
# never started here: you play, this script prepares, triggers and reads.
#
#   visual-bug.sh arm   <name>                    what to run to play with the recorder armed
#   visual-bug.sh go    <name>                    while the bug is on screen: capture this frame
#   visual-bug.sh check <name>                    did it work? (notes.txt, frame.bin, failed.txt)
#   visual-bug.sh look  <name>                    runs the frame once: replay.png (pick X,Y in it)
#   visual-bug.sh pixel <name> X,Y [--of WxH] [--lists A..B] [more replay flags]
#                                                 which commands write the pixel, with what bound
#   visual-bug.sh skip  <name> X,Y [same flags]   the same run once more per shader that wrote it,
#                                                 each left out: which one makes the artifact
#   visual-bug.sh all   <name> X,Y [flags]        pixel, then skip
#
# Env: VICTORY_EXE (default: $CARGO_TARGET_DIR/diag/victory.exe, else ./target/diag/victory.exe),
#      REC_ROOT (default D:/VIctory-data/rec), BOUND (slots told of per table, 8).
# The captures stay outside the repository (asset policy): REC_ROOT only.
set -u
HERE=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$HERE/../.." && pwd)
REC_ROOT=${REC_ROOT:-/d/VIctory-data/rec}
BOUND=${BOUND:-8}
cmd=${1:-help}; name=${2:-}
shift 2 2>/dev/null || true

exe() {
    local t
    t=$(cygpath -u "${CARGO_TARGET_DIR:-$ROOT/target}")
    echo "${VICTORY_EXE:-$t/diag/victory.exe}"
}
die() { echo "visual-bug: $*" >&2; exit 2; }
[ "$cmd" = help ] || [ -n "$name" ] || die "usage: visual-bug.sh arm|go|check|look|pixel|skip|all <name> [X,Y] [flags]"
D="$REC_ROOT/$name"

# The newest capture folder of the recording (capture-<n>), or the folder itself.
capture() {
    local c
    c=$(ls -d "$D"/capture-* 2>/dev/null | sort -V | tail -1)
    echo "${c:-$D}"
}
need_frame() {
    local c; c=$(capture)
    [ -f "$c/frame.bin" ] || die "no frame.bin in $c: run 'check $name' (failed.txt says why)"
    echo "$c"
}
replay() { "$(exe)" replay "$@"; }

case "$cmd" in
help) sed -n '2,19p' "$0" ;;

arm)
    mkdir -p "$D"
    W=$(cygpath -w "$D")
    echo "Build once (diagnostics build; the recorder is not in a release build):"
    echo "  cargo build --locked --profile diag -p victory --features diagnostics"
    echo "  (check: the exe contains the text 'A/B phase'; a played exe needs VICTORY_DLSS_SDK=<main checkout>\\third_party\\dlss"
    echo "  and VICTORY_REPLACE_PACK_DIR=<absolute path of shaders-replace\\out>, or it holds no replacement programs)"
    echo
    echo "Play with the recorder armed (cmd.exe, in the repository folder):"
    echo "  set VICTORY_RECORD=$W&& Play-VIctory.cmd diag"
    echo "  PowerShell, the developer launcher:"
    echo "  .\\scripts\\play-foxhound.ps1 -Exe <victory.exe> -Build diag -More @{ VICTORY_RECORD='$W' }"
    echo "  (Play-VIctory.cmd passes the shell's VICTORY_* on; play-foxhound.ps1 clears them, so give it through -More)"
    echo
    echo "Walk to where the bug is on screen and STAND STILL (the title stops for ~5 s while the frame is written,"
    echo "9 GB; check free space on D:). Then, from another terminal:"
    echo "  bash scripts/capture/visual-bug.sh go $name"
    echo "which only creates the file $W\\go (the recorder watches it at every present; no key or menu entry)."
    echo "Then wait for 'frame recorder: the frame is captured' in last-diag.log and run:"
    echo "  bash scripts/capture/visual-bug.sh check $name"
    echo "Or time it instead: VICTORY_RECORD_AT=<seconds> or f<presents> (docs/replay.md) when the scene is reproducible."
    ;;

go)
    [ -d "$D" ] || die "$D does not exist: was 'arm $name' run, and the game started with VICTORY_RECORD set to it?"
    : > "$D/go"
    echo "go file made: $(cygpath -w "$D")\\go. The capture starts at the game's next present; keep the bug on screen."
    ;;

check)
    c=$(capture)
    echo "folder: $c"
    [ -f "$c/frame.bin" ] && echo "frame.bin: $(du -h "$c/frame.bin" | cut -f1)" || echo "frame.bin: missing (not done, or failed)"
    [ -f "$c/failed.txt" ] && { echo "FAILED:"; cat "$c/failed.txt"; }
    if [ -f "$c/notes.txt" ]; then
        echo "notes.txt (what could not be recorded; only totals, waits of the drawing queue and the relay's copies are expected):"
        sed 's/^/  /' "$c/notes.txt"
    fi
    ;;

look)
    c=$(need_frame)
    replay "$c" --loops 1 --image "$c/look.png" | grep -i "picture\|frame\b" | head -5
    echo "picture: $(cygpath -w "$c")\\look.png (replay of the recorded frame; read X,Y from it, and say its size with --of if you read from a screenshot of another size)"
    ;;

pixel)
    c=$(need_frame)
    xy=${1:-}; [ -n "$xy" ] || die "pixel needs X,Y"; shift
    out="$c/pixel-${xy/,/x}.txt"
    replay "$c" --pixel "$xy" --bound-slots "$BOUND" "$@" | tee "$out"
    echo
    echo "== writers of the pixel, with the shader (DXIL) hashes =="
    grep -E '^[0-9]+:[0-9]+ ' "$out" | sed 's/^/  /'
    echo "saved: $out"
    ;;

skip)
    c=$(need_frame)
    xy=${1:-}; [ -n "$xy" ] || die "skip needs X,Y"; shift
    base="$c/pixel-${xy/,/x}.txt"
    [ -f "$base" ] || replay "$c" --pixel "$xy" --bound-slots 0 "$@" > "$base"
    # Writers' hashes: every 16 hex digit word after "DXIL" on a writer line.
    mapfile -t hashes < <(grep -E '^[0-9]+:[0-9]+ ' "$base" | grep -o 'DXIL [0-9a-f ]*' | sed 's/DXIL //' | tr ' ' '\n' | grep -E '^[0-9a-f]{16}$' | sort -u)
    [ "${#hashes[@]}" -gt 0 ] || die "no writer with a shader hash in $base (copies, clears and resolves have none: look at the lines there)"
    last() { grep -E ' -> ' "$1" | tail -1 | sed 's/^ *//'; }
    echo "pixel $xy, last value with every shader: $(last "$base")"
    echo "(compare with the picture: a value that changes when a shader is left out means that pass makes it)"
    for h in "${hashes[@]}"; do
        o="$c/pixel-${xy/,/x}-skip-$h.txt"
        replay "$c" --pixel "$xy" --bound-slots 0 --skip-shader "$h" "$@" > "$o" 2>&1
        replay "$c" --loops 1 --skip-shader "$h" --image "$c/skip-$h.png" > /dev/null 2>&1
        echo "  without $h: $(last "$o")   picture $(cygpath -w "$c")\\skip-$h.png"
    done
    ;;

all)
    "$0" pixel "$name" "$@" && "$0" skip "$name" "$@"
    ;;

*) die "unknown command $cmd (visual-bug.sh help)" ;;
esac
