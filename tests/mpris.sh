#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
mkdir -p "$PWD/target"
tmp=$(mktemp -d "$PWD/target/mpris.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
${CXX:-c++} -std=c++17 -O2 -fPIC -no-pie tests/mpris.cpp -o "$tmp/mpris" $(pkg-config --cflags --libs Qt6DBus)
dbus-run-session -- "$tmp/mpris"
