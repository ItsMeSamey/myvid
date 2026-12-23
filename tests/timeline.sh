#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
mkdir -p .tmp
tmp=$(mktemp -d "$PWD/.tmp/timeline.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
${RUSTC:-rustc} --edition=2021 --crate-type staticlib -O src/ui_model.rs -o "$tmp/libui_model.a"
${CXX:-c++} -std=c++17 -O2 -fPIC -no-pie tests/timeline.cpp -o "$tmp/timeline" "$tmp/libui_model.a" $(pkg-config --cflags --libs Qt6Widgets) -ldl -lpthread -lm
QT_QPA_PLATFORM=offscreen "$tmp/timeline"
