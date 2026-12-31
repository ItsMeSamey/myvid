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

Run the native deadline test separately in the isolated account. It uses
synthetic H.264 and silent AAC without a Pulse connection. A frame that
became due during worker activity should get a zero-timeout turn once.
An already due frame keeps the 5 ms poll to avoid spinning under pressure.

```bash
MYVID_ISOLATED_TEST=1 MYVID_HWDEC=software cargo test --locked --lib \
  frame_deadlines_crossed_during_worker_activity -- --ignored --nocapture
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
python3 -B tests/performance.py --backend software --memory-profile \
  --size 3840x2160 --fps 60 --seconds 4 --fixtures-from "$fixtures" \
  --queue 2 --queue 1 --repeat 3 --expect-sha256 "$sha"
python3 -B tests/performance.py --backend cuda --memory-profile --require-vram \
  --size 3840x2160 --fps 60 --seconds 4 --fixtures-from "$fixtures" \
  --queue 2 --queue 1 --repeat 3 --expect-sha256 "$sha"
```

Reject mixed uploads even if the fallback frame never reached a swap.
Per successful upload expect 12,441,600 visible bytes for NV12 or
24,883,200 for P010. Compare `cuda_visible_bytes` against `cuda_copies`,
including frames replaced before a swap. `plane_sets_created` counts GL
plane set allocations, independent of decoder registrations. Require one
set for each fixed-raster software or CUDA process. Software must report
three successful plane uploads per Y/U/V frame and the same visible byte
count as native CUDA at matching depth. These counters exclude row padding,
failed transfers and implicit driver traffic. Compare each run's
`max_unique_swap_gap_ms`, `actual_swaps`, `rss_high_water_kib_sampled`
and `nvidia_process_fb_mib` at identical fixture hash and queue depth.
A maximum gap over 33.34 ms spans more than two 60 Hz periods. Investigate
it alongside the read, send and receive maxima before attributing it to
the renderer.
`peak_draw_effect_nominal_bytes` covers the resident overlay and edge
attachments at draws. It excludes artwork, driver overhead, failed
allocations and compositor buffers. Compare the measured per-process
framebuffer samples separately. Keep the default 95% minimum swap ratio.

### Optional direct CUDA DMA-BUF experiment

This is a standalone, read-only decoder qualification. The shipping player
still uses two device-to-texture copies for CUDA. The probe borrows the
FFmpeg frame until both imported texture views have been read and GL has
finished. Only pitched NV12 and P010 in one page-exportable allocation are
eligible. Opaque CUarray surfaces, split or cropped allocations, device
mismatches and external-only texture formats must fail closed. Use the
[CUDA address-range export contract](https://docs.nvidia.com/cuda/cuda-driver-api/group__CUDA__MEM.html)
and the host's FFmpeg 9 `libavutil/hwcontext_cuda.h` when diagnosing failures.

Run as an unprivileged account on a dedicated idle GPU test host. Leave
an existing player or active GPU workload alone and defer the run. Use a
clean checkout at the reviewed commit, system FFmpeg 9 libraries, EGL,
desktop GL and an NVIDIA driver supporting DMA-BUF export. No display,
live audio, installation, CUDA toolkit or changes to driver permissions
are needed. Run these commands from the repository root in Bash. If the
4K fixtures above already exist, reuse that directory and skip generation.

```bash
set -euo pipefail
git rev-parse HEAD
cargo build --locked --release --features qa --bin myvid-decode
decoder=target/release/myvid-decode
sha256sum "$decoder"
decoder_sha=$(sha256sum "$decoder" | cut -d' ' -f1)
cargo test --locked --features qa --bin myvid-decode export_requires_one_aligned_owned_range
python3 -B tests/performance_route_counters.py
python3 -B tests/performance.py --fixtures-only --size 3840x2160 --fps 60 --seconds 4
```

Set `fixtures` to the directory printed by the generation step. Keep the
same decoder and input hashes across all three runs. Stop at the first
failure. Each child runs with desktop display and audio sink settings removed.

```bash
for backend in software cuda cuda-shared; do
  python3 -B tests/native_raster_oracle.py --backend "$backend" \
    --binary "$decoder" --expect-sha256 "$decoder_sha" \
    --fixtures-from "${fixtures:?set the fixture directory}"
done
```

Save each printed artifact directory, including both logs and results.json,
plus the GPU model and driver version. Expect 240 frames per format and the
following distinct evidence.

| Run | Required evidence per clip |
|---|---|
| software | 240 decoded frames and zero hardware frames |
| cuda | 240 registered GL uploads and `exact_gl_frames=240` |
| cuda-shared | 240 borrowed GL views of both planes and `shared_dmabuf_frames=240` |

A shared pass requires every visible byte of both planes to match FFmpeg's
download, including the low bits of each P010 word. The diagnostic does
synchronous reference downloads, GL readbacks and fresh imports. It cannot
measure presentation latency, implicit driver copies, VRAM savings or
scanout. An unsupported export or format is an unsuccessful qualification.
Keep the existing presentation path until device measurements also cover
fenced frame retirement, seek, row replacement and context teardown.
