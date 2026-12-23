#!/bin/sh
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$root"
if [ -f "$root/.tmp/clang/usr/lib/libclang.so" ]; then
    export LIBCLANG_PATH="${LIBCLANG_PATH:-$root/.tmp/clang/usr/lib}"
    if [ -d "$root/.tmp/clang/usr/lib/clang/23/include" ]; then
        export BINDGEN_EXTRA_CLANG_ARGS="${BINDGEN_EXTRA_CLANG_ARGS:--resource-dir=$root/.tmp/clang/usr/lib/clang/23}"
    fi
fi
# Keep the cold-range regression genuinely outside preload; dedicated cache
# tests separately exercise the production 32+96 MiB default.
export MYVID_COMPRESSED_CACHE_MIB="${MYVID_COMPRESSED_CACHE_MIB:-16}"
exec "$root/tests/sandbox.sh" offscreen cargo test --locked --offline --lib controller_tests:: -- --ignored --test-threads=1
