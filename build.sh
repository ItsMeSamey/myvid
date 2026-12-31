#!/bin/sh
set -eu
cd "$(dirname "$0")"
if [ "${MYVID_PORTABLE:-0}" != 1 ]; then export RUSTFLAGS="${RUSTFLAGS:-} -C target-cpu=native"; fi
# Verify the exact shared UI archive before compiling anything.
SMALLTHINGZ_UI=$(python3 -I -B scripts/stage_ui.py --cache "${SMALLTHINGZ_UI_CACHE:-build/smallthingz}")
export SMALLTHINGZ_UI
# The uninstalled QA executable deliberately retains opt-in fixture hooks.
# Keep qmake objects separate; Cargo reuses the same dependency cache.
qa=${MYVID_QA:-0}
root=$PWD
case "$qa" in
  0) cargo build --release --locked; out=build ;;
  1) cargo build --release --locked --features qa; out=build/qa ;;
  *) printf '%s\n' 'MYVID_QA must be 0 or 1' >&2; exit 2 ;;
esac
mkdir -p "$out"
cd "$out"
qmake6 "$root/myvid.pro" "MYVID_PORTABLE=${MYVID_PORTABLE:-0}" "MYVID_QA=$qa"
make -j"${MYVID_JOBS:-2}"
"$root/packaging/check-linkage.sh" ./myvid
if [ "$qa" = 0 ]; then "$root/packaging/check-release.sh" ./myvid; fi
