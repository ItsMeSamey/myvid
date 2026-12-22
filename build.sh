#!/bin/sh
set -eu
cd "$(dirname "$0")"
RUSTFLAGS="${RUSTFLAGS:-} -C target-cpu=native" cargo build --release --locked
mkdir -p build
cd build
qmake6 ../myvid.pro
make -j2
