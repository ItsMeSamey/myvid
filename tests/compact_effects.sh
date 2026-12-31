#!/bin/sh
# New exact shader resource test; no playback, audio, user files or GPU.
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
mode=${1:-all}
case "$mode" in all|--error-only|--edge-chroma-only|--edge-chroma-gles-only|--direct-chroma-only|--direct-chroma-gles-only|--presentation-receipt-only|--broad-fallback-only|--broad-fallback-gles-only|--broad-fallback-pair) ;; *) exit 2 ;; esac
work_root=${MYVID_TEST_WORK_ROOT:-"$root/target/qualification"}
mkdir -p "$work_root"
work=$(mktemp -d "$work_root/myvid-compact-check.XXXXXX")
cleanup(){ rm -rf -- "$work"; };trap cleanup EXIT
trap 'exit 143' TERM HUP;trap 'exit 130' INT
mkdir -m700 "$work"/src "$work"/home "$work"/runtime "$work"/tmp "$work"/build
mkdir -m700 "$work"/src/tests "$work"/src/ui "$work"/src/shaders "$work"/src/packaging
cp "$root/tests/compact_effects.cpp" "$work/src/tests/"
cp "$root/ui/video_program.hpp" "$root/ui/compact_effects.hpp" "$root/ui/effect_retry.hpp" "$root/ui/presentation_receipt.hpp" "$work/src/ui/"
cp "$root/shaders/native_video.vert" "$root/shaders/native_video.frag" "$work/src/shaders/"
cp "$root/packaging/myvid.qrc" "$work/src/packaging/"
local_weston=${MYVID_TEST_WESTON_ROOT:-"$root/.tmp/weston/usr"}
if command -v weston >/dev/null;then set --;else test -x "$local_weston/bin/weston";set -- --ro-bind "$local_weston" /fixture/weston;fi
bwrap --unshare-all --die-with-parent --cap-drop ALL --clearenv --ro-bind /usr /usr --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 \
 --dir /etc --ro-bind /etc/fonts /etc/fonts --ro-bind /etc/ld.so.cache /etc/ld.so.cache \
 --proc /proc --dev /dev --tmpfs /dev/shm --tmpfs /tmp --dir /run --dir /home --dir /root --dir /var \
 --dir /fixture --ro-bind "$work/src" /fixture/src --bind "$work/home" /fixture/home --bind "$work/runtime" /fixture/runtime \
 --bind "$work/tmp" /fixture/tmp --bind "$work/build" /fixture/build "$@" --chdir /fixture/build \
 --setenv PATH /usr/bin:/bin --setenv HOME /fixture/home --setenv XDG_RUNTIME_DIR /fixture/runtime --setenv TMPDIR /fixture/tmp \
 --setenv WAYLAND_DISPLAY compact --setenv QT_QPA_PLATFORM wayland --setenv XDG_SESSION_TYPE wayland \
 --setenv DBUS_SESSION_BUS_ADDRESS unix:path=/fixture/runtime/no-session --setenv DBUS_SYSTEM_BUS_ADDRESS unix:path=/fixture/runtime/no-system \
 --setenv LIBGL_ALWAYS_SOFTWARE 1 --setenv GALLIUM_DRIVER llvmpipe --setenv LP_NUM_THREADS 1 \
 --setenv __EGL_VENDOR_LIBRARY_FILENAMES /usr/share/glvnd/egl_vendor.d/50_mesa.json /bin/bash -c '
 set -euo pipefail
 for f in /dev/dri /dev/nvidiactl /dev/snd /dev/input /dev/bus/usb /run/user /home/a;do test ! -e "$f";done
 /usr/lib/qt6/rcc --name myvid -o qrc.cpp /fixture/src/packaging/myvid.qrc
 g++ -fPIC -std=c++17 -O2 /fixture/src/tests/compact_effects.cpp qrc.cpp -o compact-probe $(pkg-config --cflags --libs Qt6Gui Qt6OpenGL)
 if [[ -x /fixture/weston/bin/weston ]];then
  base=/fixture/weston; backend=$(find "$base/lib" -name headless-backend.so -print -quit);modules=${backend%/*}
  env LD_LIBRARY_PATH="$base/lib:$base/lib/weston" WESTON_MODULE_MAP="headless-backend.so=$backend;gl-renderer.so=$modules/gl-renderer.so;kiosk-shell.so=$base/lib/weston/kiosk-shell.so" "$base/bin/weston" --backend=headless --renderer=gl --shell=kiosk --socket="$WAYLAND_DISPLAY" --width=320 --height=240 --no-config --idle-time=0 --log=weston.log >/dev/null 2>&1 &
 else
  weston --backend=headless --renderer=gl --shell=kiosk --socket="$WAYLAND_DISPLAY" --width=320 --height=240 --no-config --idle-time=0 --log=weston.log >/dev/null 2>&1 &
 fi
 pid=$!;trap "kill $pid 2>/dev/null || true;wait $pid 2>/dev/null || true" EXIT
 n=0;while [[ ! -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ]];do kill -0 "$pid";((n+=1));((n<200));sleep .05;done
 grep -Ei "GL renderer:.*llvmpipe" weston.log
 if [[ $1 == --error-only ]];then
  MYVID_COMPACT_ERROR_ONLY=1 timeout 90s ./compact-probe
 elif [[ $1 == --edge-chroma-only ]];then
  MYVID_EDGE_CHROMA_ONLY=1 timeout 90s ./compact-probe
 elif [[ $1 == --edge-chroma-gles-only ]];then
  MYVID_SHADER_GLES=1 MYVID_EDGE_CHROMA_ONLY=1 timeout 90s ./compact-probe
 elif [[ $1 == --direct-chroma-only ]];then
  MYVID_DIRECT_CHROMA_ONLY=1 timeout 90s ./compact-probe
 elif [[ $1 == --direct-chroma-gles-only ]];then
  MYVID_SHADER_GLES=1 MYVID_DIRECT_CHROMA_ONLY=1 timeout 90s ./compact-probe
 elif [[ $1 == --broad-fallback-only ]];then
  MYVID_BROAD_FALLBACK_ONLY=1 timeout 90s ./compact-probe
 elif [[ $1 == --broad-fallback-gles-only ]];then
  MYVID_SHADER_GLES=1 MYVID_BROAD_FALLBACK_ONLY=1 timeout 90s ./compact-probe
 elif [[ $1 == --broad-fallback-pair ]];then
  MYVID_BROAD_FALLBACK_ONLY=1 timeout 90s ./compact-probe
  MYVID_SHADER_GLES=1 MYVID_BROAD_FALLBACK_ONLY=1 timeout 90s ./compact-probe
 elif [[ $1 == --presentation-receipt-only ]];then
  MYVID_PRESENTATION_RECEIPT_ONLY=1 timeout 90s ./compact-probe
 else
  timeout 90s ./compact-probe
  MYVID_COMPACT_ERROR_ONLY=1 timeout 90s ./compact-probe
  MYVID_EDGE_CHROMA_ONLY=1 timeout 90s ./compact-probe
  MYVID_DIRECT_CHROMA_ONLY=1 timeout 90s ./compact-probe
  MYVID_BROAD_FALLBACK_ONLY=1 timeout 90s ./compact-probe
  MYVID_PRESENTATION_RECEIPT_ONLY=1 timeout 90s ./compact-probe
  MYVID_SHADER_GLES=1 timeout 90s ./compact-probe
  MYVID_SHADER_GLES=1 MYVID_EDGE_CHROMA_ONLY=1 timeout 90s ./compact-probe
  MYVID_SHADER_GLES=1 MYVID_DIRECT_CHROMA_ONLY=1 timeout 90s ./compact-probe
  MYVID_SHADER_GLES=1 MYVID_BROAD_FALLBACK_ONLY=1 timeout 90s ./compact-probe
 fi
 ' bash "$mode"
