#!/bin/bash
# Fetches what DLSS Frame Generation needs from NVIDIA's public Streamline
# release (github.com/NVIDIA-RTX/Streamline) into third_party/streamline, which
# git ignores: the signed DLLs (sl.interposer, sl.common, sl.dlss_g, sl.reflex,
# sl.pcl, nvngx_dlssg, and nvngx_dlss, so that DLSS Super Resolution and Frame
# Generation share one folder, see src/fg.rs), the headers crates/victory-gpu/src/streamline.rs
# was written from, and the programming guides. Nothing is linked: the game
# loads sl.interposer.dll at run time, and only with VICTORY_FRAME_GEN=1.
# VICTORY_STREAMLINE_SDK names another folder (read by build.rs and, at run
# time, by src/fg.rs).
#
# The SDK is NVIDIA's (NVIDIA RTX SDKs license, third_party/streamline/license.txt):
# use on your own machine with an NVIDIA GPU, never committed or handed on.
# The release zip is some 270 MB; it is kept in third_party/streamline/.cache.
# Usage: scripts/streamline/fetch.sh [tag]   (the release last tested by default)
set -eu
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
D="${VICTORY_STREAMLINE_SDK:-$ROOT/third_party/streamline}"
TAG=${1:-v2.14.16}
ZIP="$D/.cache/streamline-sdk-$TAG.zip"
mkdir -p "$D/.cache"
if [ ! -s "$ZIP" ]; then
    curl -sSfL "https://github.com/NVIDIA-RTX/Streamline/releases/download/$TAG/streamline-sdk-$TAG.zip" -o "$ZIP.part"
    mv "$ZIP.part" "$ZIP"
fi
# Only what is used (the zip also holds Vulkan files, tools, debug builds and the whole source).
unzip -q -o "$ZIP" -d "$D" \
    'bin/x64/sl.interposer.dll' 'bin/x64/sl.common.dll' 'bin/x64/sl.dlss.dll' 'bin/x64/sl.dlss_g.dll' \
    'bin/x64/sl.reflex.dll' 'bin/x64/sl.pcl.dll' 'bin/x64/nvngx_dlssg.dll' 'bin/x64/nvngx_dlss.dll' \
    'bin/x64/reflex.license.txt' 'bin/x64/nvngx_dlss.license.txt' \
    'include/*' 'docs/ProgrammingGuide*.md' 'license.txt' 'changelog.txt' '3rd-party-licenses.md'
# Every DLL must carry NVIDIA's signature (Streamline's own advice before loading it).
if command -v powershell.exe >/dev/null 2>&1; then
    BIN=$(cygpath -w "$D/bin/x64")
    bad=$(powershell.exe -NoProfile -Command "Get-ChildItem '$BIN\\*.dll' | ForEach-Object { \$s = Get-AuthenticodeSignature \$_.FullName; if (\$s.Status -ne 'Valid' -or \$s.SignerCertificate.Subject -notmatch 'CN=NVIDIA Corporation(?:,|\$)') { \$_.Name } }" | tr -d '\r')
    if [ -n "$bad" ]; then
        echo "not signed by NVIDIA: $bad" >&2
        exit 1
    fi
fi
echo "$TAG" > "$D/TAG"
echo "Streamline SDK $TAG in $D"
