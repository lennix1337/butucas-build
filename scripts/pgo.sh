#!/bin/bash
# A release build shaped by a run of the game (profile-guided optimization), in two builds:
#   scripts/pgo.sh train   builds the instrumented exe in $PGO/train (slower in the game);
#                          play or capture with it, its counters land in $PGO/raw every 20 s
#   scripts/pgo.sh use     merges them and builds the optimized exe in $PGO/use
#   scripts/pgo.sh use-fat builds a fat-LTO candidate in $PGO/use-fat, with
#                          the same counters; compare before adopting it.
# PGO (D:/VIctory-data/pgo) is outside the tree: counters are derived from a run of the game.
# CPU (x86-64-v3) is the oldest processor the exe starts on; the title's own code needs AVX2 already.
# Needs `rustup component add llvm-tools`. FEATURES: more cargo features (mimalloc by default).
# Both builds go through --target, so build scripts and macros keep the host's plain flags, and
# without the compile cache, which does not look inside the profile.
set -eu
cd "$(dirname "$0")/.."
PGO=${PGO:-/d/VIctory-data/pgo}; mkdir -p "$PGO/raw"
CPU=${CPU:-x86-64-v3}
FEATURES=${FEATURES:-mimalloc}
W=$(cygpath -m "$PGO")
export RUSTC_WRAPPER="" CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-16}
: "${VICTORY_DLSS_SDK:?the DLSS SDK folder (third_party/dlss), or the title falls back to FSR4}"
TRIPLE=x86_64-pc-windows-msvc
case "${1:-}" in
train)
    RUSTFLAGS="-Ctarget-cpu=$CPU -Cprofile-generate=$W/raw" CARGO_TARGET_DIR="$W/train" \
        cargo build --release --locked -p victory --features "$FEATURES,pgo" --target $TRIPLE
    mkdir -p "$PGO/train/release" && cp "$PGO/train/$TRIPLE/release/victory".{exe,pdb} "$PGO/train/release/"
    ;;
use|use-fat)
    dest=use
    if [ "$1" = use-fat ]; then
        dest=use-fat
        export CARGO_PROFILE_RELEASE_LTO=fat
    fi
    "$(rustc --print sysroot | cygpath -u -f -)/lib/rustlib/$TRIPLE/bin/llvm-profdata.exe" merge -o "$W/merged.profdata" "$W/raw"
    RUSTFLAGS="-Ctarget-cpu=$CPU -Cprofile-use=$W/merged.profdata" CARGO_TARGET_DIR="$W/$dest" \
        cargo build --release --locked -p victory --features "$FEATURES" --target $TRIPLE
    mkdir -p "$PGO/$dest/release" && cp "$PGO/$dest/$TRIPLE/release/victory".{exe,pdb} "$PGO/$dest/release/"
    ;;
*) echo "usage: scripts/pgo.sh train|use|use-fat"; exit 2 ;;
esac
