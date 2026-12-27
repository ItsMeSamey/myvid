#!/bin/sh
set -eu
cd "$(dirname "$0")"
if [ "${MYVID_PORTABLE:-0}" != 1 ]; then export RUSTFLAGS="${RUSTFLAGS:-} -C target-cpu=native"; fi
version=${MYVID_BUILD_VERSION:-dev}
case "$version" in
  *[!a-zA-Z0-9._+-]*) printf '%s\n' 'Invalid MyVid build version' >&2; exit 2 ;;
esac
# Verify the exact shared UI archive before compiling anything.
SMALLTHINGZ_UI=$(python3 -I -B scripts/stage_ui.py --cache "${SMALLTHINGZ_UI_CACHE:-build/smallthingz}")
export SMALLTHINGZ_UI
cargo build --release --locked
mkdir -p build
cd build
if [ ! -f .myvid-version ] || [ "$(cat .myvid-version)" != "$version" ]; then
  rm -f main.o
  printf '%s\n' "$version" >.myvid-version
fi
qmake6 ../myvid.pro "MYVID_PORTABLE=${MYVID_PORTABLE:-0}" "MYVID_BUILD_VERSION=$version"
make -j"${MYVID_JOBS:-2}"
../packaging/check-linkage.sh ./myvid
