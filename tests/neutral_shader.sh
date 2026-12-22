#!/bin/sh
# Real production GLSL in an isolated software GL context. Never access GPU devices.
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
mkdir -p "$root/.tmp"
work=$(mktemp -d "$root/.tmp/ambient.XXXXXX")
for cmd in bwrap g++ pkg-config; do command -v "$cmd" >/dev/null; done

mode=${1:-desktop}
case "$mode" in
  desktop) flags= ;;
  gles) flags=MYVID_SHADER_GLES=1 ;;
  desktop-bench) flags=MYVID_SHADER_BENCH=1 ;;
  gles-bench) flags='MYVID_SHADER_GLES=1 MYVID_SHADER_BENCH=1' ;;
  *) exit 2 ;;
esac
mkdir -m 700 "$work/runtime"
export TMPDIR="$work"
g++ -std=c++17 -O2 -fPIC "$root/tests/neutral_shader.cpp" -o "$work/probe" $(pkg-config --cflags --libs Qt6Gui Qt6OpenGL)
bwrap --ro-bind / / --bind "$work" "$work" --dev /dev --tmpfs /dev/shm --proc /proc --unshare-pid --unshare-ipc --unshare-net --die-with-parent --clearenv \
  --setenv PATH /usr/bin:/bin --setenv HOME "$work" --setenv XDG_RUNTIME_DIR "$work/runtime" --setenv WAYLAND_DISPLAY ambient-test \
  --setenv QT_QPA_PLATFORM wayland --setenv LIBGL_ALWAYS_SOFTWARE 1 --setenv GALLIUM_DRIVER llvmpipe --setenv LP_NUM_THREADS 1 \
  --setenv __EGL_VENDOR_LIBRARY_FILENAMES /usr/share/glvnd/egl_vendor.d/50_mesa.json --setenv TMPDIR "$work" --setenv WORK "$work" --setenv TEST_FLAGS "$flags" --setenv ROOT "$root" /bin/sh -c '
set -eu
[ ! -e /dev/dri ] && [ ! -e /dev/nvidiactl ] && [ ! -e /dev/snd ]
if command -v weston >/dev/null; then
  weston --backend=headless --renderer=gl --shell=kiosk --socket="$WAYLAND_DISPLAY" --width=640 --height=480 --no-config --idle-time=0 --log="$WORK/weston.log" >/dev/null 2>&1 &
else
  base="$ROOT/.tmp/weston/usr"
  backend=$(find "$base/lib" -name headless-backend.so -print -quit); modules=${backend%/*}
  env LD_LIBRARY_PATH="$base/lib:$base/lib/weston" WESTON_MODULE_MAP="headless-backend.so=$backend;gl-renderer.so=$modules/gl-renderer.so;kiosk-shell.so=$base/lib/weston/kiosk-shell.so" "$base/bin/weston" --backend=headless --renderer=gl --shell=kiosk --socket="$WAYLAND_DISPLAY" --width=640 --height=480 --no-config --idle-time=0 --log="$WORK/weston.log" >/dev/null 2>&1 &
fi
pid=$!; trap "kill $pid 2>/dev/null || true; wait $pid 2>/dev/null || true" EXIT
n=0
while [ ! -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ]; do n=$((n+1)); [ "$n" -lt 100 ] || exit 3; sleep .05; done
nice -n 19 env $TEST_FLAGS "$WORK/probe" "$ROOT/shaders/native_video.vert" "$ROOT/tests/support/neutral_shader_baseline.frag" "$ROOT/shaders/native_video.frag"
'
