#!/bin/sh
# Actual installed/candidate player -> private Weston composited output.
# Run only in the assigned CPU/runtime lane. No host media/GPU/audio access.
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
binary=$(realpath "${1:?exact myvid executable}")
tag=${2:?unique synthetic test tag}
depth=${3:-8}
case "$tag" in *[!a-zA-Z0-9._-]*|.|..|'') exit 2;; esac
case "$depth" in 8) fmt=yuv420p;; 10) fmt=yuv420p10le;; *) exit 2;; esac
test -x "$binary"
mkdir -p "$root/.tmp"
work="$root/.tmp/ambient-gradient-$tag"
mkdir -m700 "$work"
python "$root/tests/ambient_gradient.py" frame "$work/frame.raw" --depth "$depth"
set -- -c:v libx264 -preset ultrafast -qp 0
if [ "$depth" = 10 ]; then
 set -- -c:v libx265 -preset ultrafast -x265-params pools=none:frame-threads=1:log-level=error:lossless=1
fi
# Generated static source only, 24 frames and no audio track.
ffmpeg -nostdin -v error -threads 1 -stream_loop -1 -f rawvideo -pixel_format "$fmt" -video_size 1280x720 -framerate 12 \
 -color_range tv -color_primaries bt709 -color_trc bt709 -colorspace bt709 -i "$work/frame.raw" \
 -t 2 "$@" -threads 1 -color_range tv -color_primaries bt709 -color_trc bt709 -colorspace bt709 -an "$work/synthetic.mp4"
ffmpeg -nostdin -v error -threads 1 -i "$work/synthetic.mp4" -frames:v 1 -f rawvideo -pix_fmt "$fmt" -threads 1 "$work/decoded.raw"
cmp "$work/frame.raw" "$work/decoded.raw"
rm "$work/frame.raw" "$work/decoded.raw"
bwrap --ro-bind / / --bind "$work" "$work" --bind "$root/.tmp" "$root/.tmp" --dev /dev --tmpfs /dev/shm --proc /proc \
 --unshare-pid --unshare-ipc --unshare-net --die-with-parent --clearenv \
 --setenv PATH /usr/bin:/bin --setenv HOME "$work" --setenv LIBGL_ALWAYS_SOFTWARE 1 --setenv GALLIUM_DRIVER llvmpipe --setenv LP_NUM_THREADS 1 \
 --setenv __EGL_VENDOR_LIBRARY_FILENAMES /usr/share/glvnd/egl_vendor.d/50_mesa.json --setenv MYVID_HWDEC software \
 --setenv MYVID_WESTON_SHELL kiosk --setenv MYVID_TEST_WESTON_DEBUG 1 --setenv MYVID_TEST_WESTON_SIZE 640x480 \
 "$root/tests/sandbox.sh" wayland /bin/sh -c '
set -eu
[ ! -e /dev/dri ] && [ ! -e /dev/nvidiactl ] && [ ! -e /dev/snd ]
cd "$1"
"$2" "$1/synthetic.mp4" >player.log 2>&1 & pid=$!
trap "kill $pid 2>/dev/null || :; wait $pid 2>/dev/null || :" EXIT
service=org.mpris.MediaPlayer2.myvid.instance$pid
n=0
until [ "$n" -ge 100 ]; do
  pos=$(gdbus call --session --dest "$service" --object-path /org/mpris/MediaPlayer2 --method org.freedesktop.DBus.Properties.Get org.mpris.MediaPlayer2.Player Position 2>/dev/null || :)
  if echo "$pos" | grep -Eq "int64 [1-9][0-9]{5,}"; then break; fi
  n=$((n+1)); sleep .1
done
test "$n" -lt 100
gdbus call --session --dest "$service" --object-path /org/mpris/MediaPlayer2 --method org.mpris.MediaPlayer2.Player.Pause >/dev/null
# Paused controls should auto-hide; allow the private compositor to settle.
sleep 2
# Pass the extracted Weston path through the outer script argument explicitly;
# each capture is moved before the next to avoid globbing a previous image.
capture() {
  name=$1; base=$2
  if command -v weston-screenshooter >/dev/null; then weston-screenshooter --verbose
  else env LD_LIBRARY_PATH="$base/lib:$base/lib/weston" "$base/bin/weston-screenshooter" --verbose; fi
  set -- wayland-screenshot-*.png
  test "$#" = 1; test -f "$1"; mv "$1" "$name"
}
capture first.png "$3/.tmp/weston/usr"
sleep .3
capture repeat.png "$3/.tmp/weston/usr"
' sh "$work" "$binary" "$root"
python "$root/tests/ambient_gradient.py" analyze "$work/first.png" "$work/repeat.png"
