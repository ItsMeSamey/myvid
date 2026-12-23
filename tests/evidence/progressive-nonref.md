# Validator-backed progressive MOV exact seek prefix

The existing bounded AVC/HEVC decoder discard policy extends to a
successful exact seek on an ordinary MOV/MP4 input through the registered
MyVid RAM-cache HTTP hub. Only an admitted, finite, strong ETag-backed
representation with normal seekable AVIO is eligible. An absent/stale
route, preview ZIP, unverified range, weak/date validator, failed or
retrying transfer, unsupported range, direct/adaptive source or contended
state snapshot falls back to ordinary decoding. The same codec profile,
one CUDA codec worker, external-track and PTS/DTS/duration restrictions
remain. An interrupted/rejected replacement seek or playback error
restores default decoder discard state.

Private Wayland/muted Pulse, RTX 3050, 1080p60 closed six-second GOPs.
Two adjacent baseline and candidate timed production-binary runs, six
actual displayed exact-seek samples per run, no pixel readback in timed runs:

| Input | Baseline p50/p95 ms | Candidate p50/p95 ms |
|---|---|---|
| H.264 | 351.9/548.6, 353.7/502.1 | 189.6/302.2, 189.0/309.6 |
| HEVC Main | 176.3/268.3, 163.5/276.5 | 82.3/109.6, 79.6/106.1 |
| HEVC Main10 | 179.8/281.8, 162.5/241.9 | 76.6/106.0, 86.0/154.3 |

All runs had one origin GET, exact presented PTS and hide/show/motion
lifecycle success. p95 here is the maximum of the six samples; these
measurements are fixture-specific, not guarantees for arbitrary networks.

An untimed private instrumented binary with a runtime baseline/candidate
switch transferred only the successfully uploaded target CUDA frame to
compute its visible-byte hash. All 18 exact presented targets matched
(AVC/Main NV12, Main10 P010). A separate cold 87,427,936-byte 4K60 Main10
fixture with a 16MiB RAM-cache cap also matched all six exact target P010
hashes and PTS. Both cold runs used the identical seven origin GETs
(one initial request plus six verified If-Range ETag requests).

The controller software oracle additionally compared local and remote
baseline/candidate full visible YUV hashes at ten exact targets and eight
resumed motion frames for AVC, HEVC Main, Main10 closed and Main10 open
GOP. Remote candidate early packet counts: 909/907/907/748, one GET per
run. Alternate audio still disables the prefix. The transport suite covers
identity, retry/failure, conservative validator exclusion, and stale
route lookup.

Run the controller oracle and transport tests in the usual private test
environment:

    tests/controller.sh
    cargo test --locked --lib transport::tests:: -- --test-threads=1

No decoded cache, disk cache, added runtime dependencies or normal
playback instrumentation are introduced by this change.
