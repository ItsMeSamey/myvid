#!/bin/sh
set -eu
cd "$(dirname "$0")"
cargo build --release
mkdir -p build
cd build
qmake6 ../myvid.pro
make -j2
