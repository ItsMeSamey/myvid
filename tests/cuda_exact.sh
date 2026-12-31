#!/usr/bin/env bash
# Compare visible Y and UV bytes. Readbacks make this unsuitable for timing.
set -euo pipefail
bin=${1:?usage: cuda_exact.sh DECODER --software|--cuda}
mode=${2:?select --software or --cuda}
unset MYVID_TEST_CUDA_SHARED MYVID_TEST_CUDA_GL MYVID_TEST_CUDA_EXACT MYVID_TEST_CUDA_DRIVER MYVID_NATIVE_AUDIO_SINK
case "$mode" in
    --software) gpu=0 ;;
    --cuda) gpu=24; export MYVID_TEST_CUDA_GL=1 MYVID_TEST_CUDA_EXACT=1 ;;
    *) exit 2 ;;
esac
dir=$(mktemp -d)
trap 'rm -f "$dir/8.mp4" "$dir/10.mp4"; rmdir "$dir"' EXIT
sha256sum "$bin"
for depth in 8 10; do
    encode=(-c:v libx264)
    pixel=yuv420p
    if [[ $depth == 10 ]]; then
        encode=(-c:v libx265 -x265-params pools=none:frame-threads=1:log-level=error)
        pixel=yuv420p10le
    fi
    file="$dir/$depth.mp4"
    ffmpeg -nostdin -loglevel error -f lavfi \
        -i "testsrc2=size=638x358:rate=24:duration=1,format=$pixel" \
        -an "${encode[@]}" -threads 2 -preset fast -pix_fmt "+$pixel" "$file"
    sha256sum "$file"
    result=$("$bin" "$file" "$mode")
    printf '%s\n' "$result"
    grep -Eq "^backend=${mode#--} elapsed_ms=[0-9]+ frames=24 gpu_frames=$gpu cuda_planes=$gpu gl_frames=$gpu width=638 height=358 " <<<"$result"
    if [[ $mode == --cuda ]]; then
        grep -Fxq 'exact_gl_frames=24' <<<"$result"
    fi
done
