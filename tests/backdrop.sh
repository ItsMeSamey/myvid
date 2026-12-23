#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
mkdir -p .tmp
g++ -fPIC -std=c++17 -O2 $(pkg-config --cflags Qt6Widgets) tests/backdrop.cpp -o .tmp/backdrop-test $(pkg-config --libs Qt6Widgets)
QT_QPA_PLATFORM=offscreen .tmp/backdrop-test
