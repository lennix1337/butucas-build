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
# The replacement programs the exe holds (crates/victory-gpu/build.rs): VICTORY_REPLACE_PACK_DIR, else
# shaders-replace/out beside the data folder when that is there. Without them the build warns and says so here.
data=${VICTORY_DATA_DIR:-D:/VIctory-data/data}
pack=${VICTORY_REPLACE_PACK_DIR:-$(dirname "$(cygpath -m "$data")")/shaders-replace/out}
if [ -d "$pack" ]; then
    export VICTORY_REPLACE_PACK_DIR="$(cygpath -m "$pack")"
    # Cargo sees a changed file by its time alone, and a set copied back keeps its old ones: the content decides too.
    export VICTORY_REPLACE_PACK_STAMP=$(cd "$pack" && find . -type f -print0 | LC_ALL=C sort -z | xargs -0 sha256sum | sha256sum | cut -c1-16)
    echo "pgo: replacement programs packed from $VICTORY_REPLACE_PACK_DIR"
elif [ -n "${VICTORY_REPLACE_PACK_DIR:-}" ]; then
    echo "pgo: VICTORY_REPLACE_PACK_DIR is not a folder: $pack" >&2
    exit 2
else
    echo "pgo: NO replacement programs in this build (no folder $pack): host ray tracing uses the ones the preload translates (VICTORY_RT_AUTO)" >&2
fi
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
