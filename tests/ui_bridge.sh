#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
mkdir -p .tmp
tmp=$(mktemp -d "$PWD/.tmp/ui-bridge.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
for model in ui_controls ui_model ui_presentation; do
  printf '#[path="%s/src/%s.rs"] mod %s;\n' "$PWD" "$model" "$model"
done > "$tmp/models.rs"
${RUSTC:-rustc} --edition=2021 --crate-type staticlib -O "$tmp/models.rs" -o "$tmp/libmodels.a"
${CXX:-c++} -std=c++17 -O2 -Wall -Wextra tests/ui_bridge.cpp "$tmp/libmodels.a" -ldl -lpthread -lm -o "$tmp/ui_bridge"
"$tmp/ui_bridge"
