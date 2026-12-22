#!/bin/sh
set -eu
cd "$(dirname "$0")"
if [ "${MYVID_PORTABLE:-0}" != 1 ]; then export RUSTFLAGS="${RUSTFLAGS:-} -C target-cpu=native"; fi
cargo build --release --locked
mkdir -p build
cd build
qmake6 ../myvid.pro "MYVID_PORTABLE=${MYVID_PORTABLE:-0}"
make -j"${MYVID_JOBS:-2}"
../packaging/check-linkage.sh ./myvid
