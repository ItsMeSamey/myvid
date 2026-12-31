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

### Native 4K comparison

MyVid copies Y and UV at native dimensions into registered GL textures.
The presentation shader scales the image to the window. Compare one and
two queued frames on identical inputs. Generate the clips once and set
`fixtures` to the printed directory.

```bash
python3 -B tests/performance.py --fixtures-only --size 3840x2160 --fps 60 --seconds 4
```

Use the same standalone QA decoder for both correctness checks. Software
checks dimensions and frame counts. CUDA additionally compares all visible
plane bytes with an FFmpeg download from each decoded surface. Require 240
verified frames per format. Run the separate Qt benchmark without readback.

```bash
decoder=target/release/myvid-decode
decoder_sha=$(sha256sum "$decoder" | cut -d' ' -f1)
for backend in software cuda; do
  python3 -B tests/native_raster_oracle.py --binary "$decoder" --backend "$backend" \
    --expect-sha256 "$decoder_sha" --fixtures-from "${fixtures:?set the fixture directory}"
done
python3 -B tests/performance.py --backend cuda --memory-profile --require-vram \
  --size 3840x2160 --fps 60 --seconds 4 --fixtures-from "$fixtures" \
  --queue 2 --queue 1 --repeat 3 --expect-sha256 "$sha"
```

Reject mixed uploads even if the fallback frame never reached a swap.
Per successful upload expect 12,441,600 visible bytes for NV12 or
24,883,200 for P010. Compare `cuda_visible_bytes` against `cuda_copies`,
including frames replaced before a swap. `plane_sets_created` counts GL
plane set allocations, independent of decoder registrations.
`peak_draw_effect_nominal_bytes` covers the resident overlay and edge
attachments at draws. It excludes artwork, driver overhead, failed
allocations and compositor buffers. Compare the measured per-process
framebuffer samples separately. Keep the default 95% minimum swap ratio.
