# Early HEVC NONREF exact-seek evidence (RTX 3050)

The FFmpeg n9.1 HEVC decoder explicitly skips only non-reference NALs
when AVDiscard is NONREF:
[libavcodec/hevc/hevcdec.c](https://github.com/FFmpeg/FFmpeg/blob/n9.1/libavcodec/hevc/hevcdec.c).
The existing bounded AVC seek-prefix policy is retained: local regular
MOV, progressive 4:2:0, one CUDA codec worker, exact (not preview) seek,
no alternate audio/subtitle timeline, and known noncorrupt whole-packet
PTS/DTS/duration strictly before the guarded target. Main and Main10
HEVC in hvc1/hev1 are qualified; all other cases stay on full decoding.

Private Wayland/Pulse, same temporary instrumented binary for both
modes, 1080p60 synthetic closed six-second GOPs. Untimed validation
transferred each actual target CUDA frame only after successful upload,
and digested visible unpadded NV12 (Main) or P010 (Main10).
All six displayed exact/swapped PTS+64-bit byte fingerprints matched
for each input; no transfer/readback in timed runs. A separate open-GOP
Main10 1080p60 pair also matched all six target P010 hashes and PTS.

| Input | Baseline p50/p95 ms | Candidate p50/p95 ms |
|---|---|---|
| HEVC8 hvc1 | 164.98/242.29, 161.28/225.31 | 83.61/112.59, 70.46/91.25 |
| HEVC10 hev1 | 167.29/250.77, 157.10/224.45 | 85.76/114.61, 84.10/111.28 |

The controller oracle now exercises AVC, HEVC Main and Main10 closed GOPs
plus Main10 open GOPs, compares
ten exact seek-frame visible-byte fingerprints and PTS plus eight
resumed motion frames per codec, confirms private audio resumes,
and checks that external audio disables the prefix. Run it in the
existing private null-audio sandbox:

```sh
tests/controller.sh
```

This is measured on those fixtures, not a bound for all movies. It
does not replace exact-frame decoding, retain decoded seek caches, or
change adaptive/network decoding. Normal playback has no instrumentation.

The exact stripped v42 package (binary SHA-256
`4215481b9970f5b42da68fc31ce130f76430057943ade61a0182a8a73770f1d4`)
passed all six exact seeks in each HEVC cohort: Main p50/p95 68.92/88.08ms,
Main10 69.40/94.61ms. H.264's unchanged policy had a 318ms tail in the
first run versus the 300ms advisory threshold; an adjacent v41/v42
recheck measured 191.16/263.92ms and 191.37/269.17ms respectively.
