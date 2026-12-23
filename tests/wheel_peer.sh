#!/bin/sh
set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)
mkdir -p "$root/.tmp"
run=$(mktemp -d "$root/.tmp/wheel-peer.XXXXXX")
trap 'rm -rf -- "$run"' EXIT
${CXX:-c++} -std=c++17 -O2 -Wall -Wextra "$root/tests/wheel_peer.cpp" -o "$run/check"
"$run/check" "$run"
