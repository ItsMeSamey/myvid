#!/bin/sh
set -eu
cd "$(dirname "$0")"
if [ "${MYVID_PORTABLE:-0}" != 1 ]; then export RUSTFLAGS="${RUSTFLAGS:-} -C target-cpu=native"; fi
if [ "${MYVID_NATIVE:-0}" = 1 ]; then cargo build --release --locked --features native-decoder; else cargo build --release --locked; fi
mkdir -p build
cd build
qmake6 ../myvid.pro "MYVID_PORTABLE=${MYVID_PORTABLE:-0}" "MYVID_NATIVE=${MYVID_NATIVE:-0}"
make -j2
