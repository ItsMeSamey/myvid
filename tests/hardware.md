# Synthetic decoder and presentation checks

Use a clean checkout on a Linux test host with the pinned UI inputs from
the README, build dependencies, FFmpeg with libx264 and libx265, Qt Wayland,
Weston, D-Bus, PipeWire, WirePlumber and pactl. Leave any live player alone.
The performance benchmark defers if the installed player is active. Use an isolated
test account with access to the target GPU. No media input or installation
is needed. The scripts generate test patterns and use private Wayland and
muted audio sessions.

Build the QA executable once per checkout. Run from the repository root
in Bash. The QA executable includes counters and must stay out of packages.

```bash
set -eu
MYVID_PORTABLE=1 MYVID_QA=1 ./build.sh
sha=$(sha256sum build/qa/myvid | cut -d' ' -f1)
git rev-parse HEAD
python3 -B tests/performance_route_counters.py
python3 -B tests/queue_ui.py --binary build/qa/myvid
python3 -B tests/seek.py --backend software --format h264-8 --expect-sha256 "$sha"
```

## VAAPI

Select the render node used by the test compositor. Change the example
node if needed. The player verifies the device identity against EGL.
An explicit VAAPI run enables import only in that test child.

```bash
export MYVID_VAAPI_RENDER_NODE=/dev/dri/renderD128
python3 -B tests/performance.py --backend software --backend vaapi \
  --format h264-8 --memory-profile --queue 2 --queue 1 --repeat 3 \
  --expect-sha256 "$sha"
```

Require the exact node match, VAAPI backend and a DMA-BUF import for
every accepted swap. CPU uploads indicate fallback. Repeat with
`--format hevc-10` on a Main 10 capable device.

## NVIDIA

Use a host with CUDA/GL interop and per-process framebuffer accounting
in nvidia-smi. First check the standalone QA decoder. It generates 24
frames each of H.264 8-bit and HEVC Main 10 with non-aligned dimensions.
The software command checks fixture decoding only. CUDA must report
`exact_gl_frames=24` twice. This compares every visible Y and interleaved UV
byte against an FFmpeg download of the same decoded surface. It tests
the interop copy, independently of color conversion and compositor output.
The synchronous downloads belong only in this separate correctness test.

```bash
tests/cuda_exact.sh target/release/myvid-decode --software
tests/cuda_exact.sh target/release/myvid-decode --cuda
```

Run performance tests separately without diagnostic readback.

```bash
python3 -B tests/performance.py --backend cuda --memory-profile --require-vram \
  --queue 2 --queue 1 --repeat 3 --expect-sha256 "$sha"
python3 -B tests/performance.py --backend cuda --size 3840x2160 \
  --format hevc-10 --memory-profile --require-vram \
  --repeat 3 --expect-sha256 "$sha"
python3 -B tests/seek.py --backend cuda --expect-sha256 "$sha"
```

Record the commit, binary and fixture hashes and retain the JSON and logs
from the printed scratch paths for each run. Compare equal fixtures and
queue limits with the production baseline. Check first paint time, maximum swap
gap, dropped frames, seek p95 and accepted swaps before interpreting memory
changes. Inspect CPU uploads separately from CUDA device copies and VAAPI
imports. For a pure CUDA route require all accepted swaps to be CUDA copies.
An accepted Qt swap does not establish compositor scanout. Nominal texture
bytes, configured pool sizes and sampled process framebuffer usage are
different measurements. Report missing hardware or counters as unverified.

### Fitted CUDA comparison

Keep the same clips for both routes. Generate four seconds of each format
once. Use the directory printed by the first command as `fixtures`.

```bash
python3 -B tests/performance.py --fixtures-only --size 3840x2160 --fps 60 --seconds 4
```

Run the readback oracle first. It checks a deliberately odd 1919×1079
raster, including both chroma components. Require both formats to pass
with 240 CUDA frames and 240 GL uploads each. The later timing run uses
a separate 1920×1080 compositor. Keep both binary hashes in the receipt.

```bash
decoder=target/release/myvid-decode
decoder_sha=$(sha256sum "$decoder" | cut -d' ' -f1)
python3 -B tests/cuda_fit_oracle.py --binary "$decoder" \
  --expect-sha256 "$decoder_sha" --fixtures-from "${fixtures:?set the fixture directory}"
python3 -B tests/performance.py --backend cuda --memory-profile --require-vram \
  --size 3840x2160 --fps 60 --seconds 4 --fixtures-from "$fixtures" \
  --cuda-fit native --cuda-fit fitted --repeat 3 --expect-sha256 "$sha"
```

Keep the default 95% minimum presentation ratio. Reject a comparison with
fallback uploads, missing per-process samples or unequal fixture hashes.
For each format report median and worst first paint, swap gap, CPU time
and sampled framebuffer use across repeats. Compare equal queue limits.
Check paused seek recovery and queue advance separately before changing
defaults. A lower nominal texture size alone cannot establish VRAM savings.
