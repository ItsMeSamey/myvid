#!/bin/sh
# Both processes run in the same private configuration and muted Wayland
# environment. Ordinary self-tests continue to suppress preference writes.
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
first=$(realpath "${1:?first private test media}")
second=$(realpath "${2:?second private test media}")
bin=$(realpath "${MYVID_TEST_BIN:-$root/build/qa/myvid}")
exec "$root/tests/sandbox.sh" wayland sh -c '
 set -eu
 mkdir -p "$XDG_CONFIG_HOME/myvid"
 printf "[General]\nvideoSpeed=14\nvolume=35\n" >"$XDG_CONFIG_HOME/myvid/myvid.conf"
 MYVID_PREFS_TEST=write MYVID_PREFS_SECOND="$2" "$3" --self-test "$1"
 MYVID_PREFS_TEST=read "$3" --self-test "$2"
' sh "$first" "$second" "$bin"
