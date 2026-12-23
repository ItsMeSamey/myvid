#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
mkdir -p .tmp
tmp=$(mktemp -d "$PWD/.tmp/timeline.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
${CXX:-c++} -std=c++17 -O2 -fPIC -no-pie tests/timeline.cpp -o "$tmp/timeline" $(pkg-config --cflags --libs Qt6Widgets)
QT_QPA_PLATFORM=offscreen "$tmp/timeline"
