# Early H.264 NONREF exact-seek evidence

The CPU regression runs without a window or GPU in the normal muted private
controller sandbox:

```sh
tests/controller.sh
# Or just this oracle:
tests/sandbox.sh offscreen cargo test --locked --offline --lib nonref_exact_seek_pixels_and_resumed_motion -- --ignored --nocapture
```

It compares visible Y/U/V bytes and actual decoder PTS for ten exact seeks
and eight advancing frames after Resume. Test-only CPU injection exercises
the production NONREF prefix; the external-audio case stays on full decoding.

[h264-nonref-cuda-1080p60.json](h264-nonref-cuda-1080p60.json) records two
alternating control/candidate timing pairs and a separate untimed pixel
oracle pair. Both modes used the same binary within each pair, the same
60 fps synthetic B-frame input (6 s GOP) and private Wayland/Pulse. All
runs completed the exact-ticket swapped-frame and hide/show checks. The
untimed artifact digested visible, unpadded NV12 from the actual CUDA
frame, after successful native upload, once per observed epoch; no readback
was used in the timed artifact. Values in the JSON are measured results,
not guarantees for different encodings, drivers, or GPUs.

For a future **idle** test GPU, [h264-nonref-cuda-probe.patch](h264-nonref-cuda-probe.patch)
is the off-tree instrumentation diff for source commit `6f6e9d9`.
Apply it only to a temporary source checkout with `git apply --unidiff-zero`
and build there. It is not part of normal playback. Prepare synthetic
media using `tests/seek.py --fixtures-only`. Run the same private binary
and H.264 fixture twice via `tests/seek.py --backend cuda --format h264-8`,
using `MYVID_HW_MEMORY_PROFILE=1` for both and
`MYVID_AB_NO_AVC_NONREF=1` only for the control. Omit
`MYVID_AB_AVC_GPU_PIXELS` for timing; set it to `1` in both modes for
the separate visible NV12 comparison. The first field in each
`MYVID_GPU_PIXELS` record is the epoch, which must match the actual
`MYVID_SEEK_JSON` swap before comparing PTS and fingerprints across modes.
Do not run either CUDA cohort while an installed MyVid process is active.
