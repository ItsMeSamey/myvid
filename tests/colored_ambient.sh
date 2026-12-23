#!/bin/sh
# Actual colored diffusion compositor capture. Thermal lane required.
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
binary=$(realpath "${1:?exact myvid executable}")
tag=${2:?unique tag}
depth=${3:?8 or 10}
aspect=${4:?wide or narrow}
case "$tag" in *[!a-zA-Z0-9._-]*|.|..) exit 2;; esac
case "$depth" in 8) fmt=yuv420p;; 10) fmt=yuv420p10le;; *) exit 2;;esac
case "$aspect" in wide) width=1536;height=640;; narrow) width=1536;height=928;; *)exit 2;;esac
work="$root/.tmp/colored-$tag"
mkdir -p "$root/.tmp"
mkdir -m700 "$work"
# Deliberately colored edge segments, with diagonal depth and a mild
# luma gradient. Generate exact limited-range planes at both bit depths.
fixture="$root/.tmp/colored-combined-source-$depth-$aspect.mp4"
raw="$work/frame.raw"
python - "$raw" "$width" "$height" "$depth" <<'PYFRAME'
import math,struct,sys
file,w,h,depth=sys.argv[1:]
w,h,depth=map(int,(w,h,depth));scale=1 if depth==8 else 4
pack=lambda a: bytes(a) if depth==8 else struct.pack('<'+'H'*len(a),*(v*scale for v in a))
palette=((68,178),(170,75),(104,166),(154,114),(92,101),(159,168))
with open(file,'wb') as f:
    for y in range(h):
        f.write(pack([max(20,min(200,80+int(14*math.sin(x/210+y/73))+int(16*y/h))) for x in range(w)]))
    for channel in (0,1):
        for y in range(h//2):
            # Close to the edge, vertical color segments. Deeper inside,
            # a diagonal traverses the same color neighborhoods.
            shift=max(0,min(y,h//2-1-y)-12)//2
            def color(x):
                if abs(x-w/4)<w/12:
                    return (64,192)[channel] if abs(x-w/4)<w/96 else 128
                return palette[((x+shift)//36)%len(palette)][channel]
            f.write(pack([color(x) for x in range(w//2)]))
PYFRAME
set -- -c:v libx264 -preset ultrafast -qp 0
if [ "$depth" = 10 ]; then
 set -- -c:v libx265 -preset ultrafast -x265-params pools=none:frame-threads=1:log-level=error:lossless=1
fi
if [ ! -s "$fixture" ]; then
 ffmpeg -nostdin -v error -threads 1 -stream_loop -1 -f rawvideo -pixel_format "$fmt" -video_size "${width}x${height}" -framerate 24 -color_range tv -color_primaries bt709 -color_trc bt709 -colorspace bt709 -i "$raw" -f lavfi -i anullsrc=r=48000:cl=stereo \
  -t 4 "$@" -threads 1 -color_range tv -color_primaries bt709 -color_trc bt709 -colorspace bt709 -c:a aac "$work/dark.mp4"
else
 ln "$fixture" "$work/dark.mp4"
fi
ffmpeg -nostdin -v error -threads 1 -i "$work/dark.mp4" -frames:v 1 -f rawvideo -pix_fmt "$fmt" -threads 1 "$work/decoded.raw"
cmp "$raw" "$work/decoded.raw"
rm "$raw" "$work/decoded.raw"
if [ ! -s "$fixture" ]; then ln "$work/dark.mp4" "$fixture"; fi
bwrap --ro-bind / / --bind "$work" "$work" --bind "$root/.tmp" "$root/.tmp" --dev /dev --tmpfs /dev/shm --proc /proc --unshare-pid --unshare-ipc --unshare-net --die-with-parent --clearenv \
 --setenv PATH /usr/bin:/bin --setenv HOME "$work" --setenv LIBGL_ALWAYS_SOFTWARE 1 --setenv GALLIUM_DRIVER llvmpipe --setenv LP_NUM_THREADS 1 \
 --setenv __EGL_VENDOR_LIBRARY_FILENAMES /usr/share/glvnd/egl_vendor.d/50_mesa.json --setenv MYVID_HWDEC software --setenv MYVID_WESTON_SHELL kiosk --setenv MYVID_TEST_WESTON_DEBUG 1 \
 "$root/tests/sandbox.sh" wayland /bin/sh -c '
set -eu
[ ! -e /dev/dri ] && [ ! -e /dev/nvidiactl ] && [ ! -e /dev/snd ]
cd "$1"; "$2" "$1/dark.mp4" >player.log 2>&1 & pid=$!
trap "kill $pid 2>/dev/null || :; wait $pid 2>/dev/null || :" EXIT
service=org.mpris.MediaPlayer2.myvid.instance$pid
n=0
until [ "$n" -ge 100 ]; do
  pos=$(gdbus call --session --dest "$service" --object-path /org/mpris/MediaPlayer2 --method org.freedesktop.DBus.Properties.Get org.mpris.MediaPlayer2.Player Position 2>/dev/null || :)
  if echo "$pos" | grep -Eq "int64 [1-9][0-9]{6,}"; then break; fi
  n=$((n+1));sleep .1
done
test "$n" -lt 100
gdbus call --session --dest "$service" --object-path /org/mpris/MediaPlayer2 --method org.mpris.MediaPlayer2.Player.Pause >/dev/null
sleep 4
base="$3/.tmp/weston/usr"
env LD_LIBRARY_PATH="$base/lib:$base/lib/weston" "$base/bin/weston-screenshooter" --verbose
set -- wayland-screenshot-*.png
test "$#" = 1; test -f "$1"; mv "$1" final.png
' sh "$work" "$binary" "$root"
printf '%s\n' "$work/final.png"
