#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
ui_root=$(python3 -I -B scripts/stage_ui.py --cache "${SMALLTHINGZ_UI_CACHE:-build/smallthingz}")
mkdir -p .tmp
tmp=$(mktemp -d "$PWD/.tmp/scroll-style.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
${CXX:-c++} -std=c++17 -O2 -fPIC -no-pie -I"$ui_root/qt/include" tests/scroll_style.cpp -o "$tmp/scroll" $(pkg-config --cflags --libs Qt6Widgets)
for scale in 1 1.25 2; do
 env -u QT_QPA_PLATFORMTHEME -u GTK_THEME QT_QPA_PLATFORM=offscreen QT_SCALE_FACTOR="$scale" "$tmp/scroll"
done
