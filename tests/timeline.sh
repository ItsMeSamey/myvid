#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
ui_root=$(python3 -I -B scripts/stage_ui.py --cache "${SMALLTHINGZ_UI_CACHE:-build/smallthingz}")
mkdir -p .tmp
tmp=$(mktemp -d "$PWD/.tmp/timeline.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
${RUSTC:-rustc} --edition=2021 --crate-type staticlib -O src/ui_model.rs -o "$tmp/libui_model.a"
${CXX:-c++} -std=c++17 -O2 -fPIC -no-pie -I"$ui_root/qt/applications/myvid/include" tests/timeline.cpp -o "$tmp/timeline" "$tmp/libui_model.a" $(pkg-config --cflags --libs Qt6Widgets) -ldl -lpthread -lm
for scale in 1 1.25 2; do
  env -u QT_QPA_PLATFORMTHEME -u GTK_THEME QT_QPA_PLATFORM=offscreen QT_SCALE_FACTOR="$scale" "$tmp/timeline"
done
