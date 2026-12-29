#!/bin/sh
# Isolated software Qt input regression; no device or user config access.
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
binary=$(realpath "${1:-$root/build/qa/myvid}")
mkdir -p "$root/.tmp"
work=$(mktemp -d "$root/.tmp/wheel-ui.XXXXXX")
ffmpeg -nostdin -v error -threads 1 -f lavfi -i testsrc2=size=320x180:rate=24 -f lavfi -i anullsrc=r=48000:cl=stereo -t 24 -c:v libx264 -preset ultrafast -threads 1 -c:a aac "$work/source.mp4"
export LIBGL_ALWAYS_SOFTWARE=1 MYVID_HWDEC=software CUDA_VISIBLE_DEVICES=-1 LIBVA_DRIVER_NAME=invalid LP_NUM_THREADS=1
export MYVID_WESTON_SHELL=desktop MYVID_WHEEL_TEST=1
for variant in generic inherited; do
 "$root/tests/sandbox.sh" wayland /bin/sh -c '
set -eu
if [ "$1" = inherited ]; then
  mkdir -p "$XDG_CONFIG_HOME/mywm"
  printf "mouse_scroll_multiplier = 2.5\\n" > "$XDG_CONFIG_HOME/mywm/input.conf"
  export XDG_CURRENT_DESKTOP=mywm XDG_SESSION_DESKTOP=mywm MYVID_WHEEL_EXPECT_FACTOR=1000000
else
  export XDG_CURRENT_DESKTOP=weston XDG_SESSION_DESKTOP=weston MYVID_WHEEL_EXPECT_FACTOR=1000000
fi
exec "$2" --self-test "$3"
' sh "$variant" "$binary" "$work/source.mp4" >"$work/$variant.log" 2>&1 || { cat "$work/$variant.log";exit 1; }
 grep 'WHEEL_SELFTEST PASS' "$work/$variant.log"
done
