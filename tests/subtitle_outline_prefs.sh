#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
binary=$(realpath "${1:-build/qa/myvid}")
mkdir -p .tmp
tmp=$(mktemp -d "$PWD/.tmp/subtitle-outline-prefs.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
ffmpeg -nostdin -v error -f lavfi -i testsrc2=size=320x180:rate=24 -f lavfi -i sine=frequency=440:sample_rate=48000 -t 8 -threads 1 -c:v libx264 -preset ultrafast -c:a aac "$tmp/source.mp4"
MYVID_WESTON_SHELL=desktop tests/sandbox.sh wayland sh -c '
 set -eu
 unset MYVID_TEST_NO_PREFS
 export MYVID_SUBTITLE_OUTLINE_PREFS_TEST=1
 mkdir -p "$XDG_CONFIG_HOME/myvid"
 # Old user profile: custom foreground/background but no outline keys.
 printf "[General]\nsubtitleForeground=#aaddff\nsubtitleBackground=#123456\nsubtitleBgAlpha=91\n" > "$XDG_CONFIG_HOME/myvid/myvid.conf"
 "$1" --self-test "$2"
 MYVID_OUTLINE_PREFS_READ=1 "$1" --self-test "$2"
' sh "$binary" "$tmp/source.mp4"
