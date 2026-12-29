#!/bin/sh
# Real Qt hide/show or optional private MyWM workspace suspension.
# Run under an approved isolated software test lane, never user's desktop.
set -eu
cd "$(dirname "$0")/.."
binary=$(realpath "${1:-build/qa/myvid}")
mkdir -p .tmp
tmp=$(mktemp -d "$PWD/.tmp/exposure.XXXXXX")
echo "Exposure evidence: $tmp"
export LIBGL_ALWAYS_SOFTWARE=1 MYVID_HWDEC=software CUDA_VISIBLE_DEVICES=-1 LIBVA_DRIVER_NAME=invalid
export LP_NUM_THREADS=1 MYVID_WESTON_SHELL=desktop MYVID_EXPOSURE_TEST=1 MYVID_EXPOSURE_LOSS_TEST=1 MYVID_HW_MEMORY_PROFILE=1
export __EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json
ffmpeg -nostdin -hide_banner -loglevel error -f lavfi -i testsrc2=size=768x320:rate=24 \
 -f lavfi -i sine=frequency=440:sample_rate=48000 -t 24 -threads 1 -c:v libx264 \
 -preset ultrafast -c:a aac -movflags +faststart "$tmp/source.mp4"
ffmpeg -nostdin -hide_banner -loglevel error -f lavfi -i testsrc2=size=768x320:rate=24 \
 -t 8 -threads 1 -c:v libx264 -preset ultrafast -an "$tmp/video-only.mp4"
export MYVID_EXPOSURE_VIDEO_ONLY="$tmp/video-only.mp4"
if [ "$#" -ge 2 ]; then
 wm=$(realpath "$2")
 MYVID_EXPOSURE_EXTERNAL=1 tests/sandbox.sh wayland python tests/support/exposure_nested.py "$binary" "$wm" "$tmp/source.mp4" "$tmp"
else
 tests/sandbox.sh wayland "$binary" --self-test "$tmp/source.mp4" >"$tmp/myvid.log" 2>&1 || { cat "$tmp/myvid.log";exit 1; }
 cat "$tmp/myvid.log"
fi
grep 'EXPOSURE_SELFTEST PASS' "$tmp/myvid.log"
