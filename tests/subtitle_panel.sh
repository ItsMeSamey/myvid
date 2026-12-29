#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
binary=$(realpath "${1:-build/qa/myvid}")
mkdir -p .tmp
tmp=$(mktemp -d "$PWD/.tmp/subtitle-panel.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
ffmpeg -nostdin -hide_banner -loglevel error -f lavfi -i testsrc2=size=320x180:rate=24 \
 -f lavfi -i sine=frequency=440:sample_rate=48000 -t 12 -threads 1 -c:v libx264 -preset ultrafast -c:a aac \
 -metadata title="Fixture Named Movie" "$tmp/source.mp4"
# Optional real nested MyWM/XTest runner, under a no-device outer bwrap.
if [ -n "${MYVID_NATIVE_PANEL_WHEEL_WRAPPER:-}" ]; then
 tests/sandbox.sh offscreen "$MYVID_NATIVE_PANEL_WHEEL_WRAPPER" python tests/support/native_panel_wheel.py "$binary" "$tmp/source.mp4"
 exit $?
fi
MYVID_WESTON_SHELL=desktop tests/sandbox.sh wayland sh -c '
 set -eu
 test "$MYVID_ISOLATED_TEST" = 1
 mkdir -p "$XDG_CACHE_HOME/myvid/subtitles"
 printf "1\n00:00:00,000 --> 00:00:10,000\nCached fixture subtitle\n" >"$XDG_CACHE_HOME/myvid/subtitles/424242.srt"
 export MYVID_SUBTITLE_SEARCH_TEST=1 MYVID_TEST_SUBTITLE_TITLE="Fixture Named Movie"
 exec "$1" --self-test "$2"
' sh "$binary" "$tmp/source.mp4"
