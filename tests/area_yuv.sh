#!/bin/sh
# No real-device or active desktop access for the default oracle.
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
work=$(mktemp -d "$root/.tmp/area-yuv.XXXXXX")
g++ -std=c++17 -O2 -fPIC "$root/tests/area_yuv.cpp" -o "$work/probe" $(pkg-config --cflags --libs Qt6Gui Qt6OpenGL)
if [ "${1:-software}" = gpu ]; then
    if pgrep -x myvid >/dev/null; then echo "User player active; defer GPU benchmark";exit 2;fi
    if [ "$#" -gt 1 ]; then
        MYVID_AREA_GPU=1 "$root/tests/sandbox.sh" wayland "$work/probe" "$root/shaders/native_video.vert" "$root/shaders/native_video.frag" "$2"
    else
        MYVID_AREA_GPU=1 "$root/tests/sandbox.sh" wayland "$work/probe" "$root/shaders/native_video.vert" "$root/shaders/native_video.frag"
    fi
else
    LIBGL_ALWAYS_SOFTWARE=1 __EGL_VENDOR_LIBRARY_FILENAMES=/usr/share/glvnd/egl_vendor.d/50_mesa.json "$root/tests/sandbox.sh" wayland "$work/probe" "$root/shaders/native_video.vert" "$root/shaders/native_video.frag"
fi
