#!/usr/bin/env python3
"""Verify native 4K fixtures and optional CUDA readback independently of timing."""
import argparse
import json
import os
from pathlib import Path
import re
import resource
import subprocess
import sys
import tempfile
import time
from types import SimpleNamespace

sys.dont_write_bytecode = True
from performance import FORMATS, SCRATCH, checksum, fixture, installed_player_active, terminate


def valid_receipt(text, backend):
    # One complete summary from the selected child. Never accept a fallback.
    counts = re.findall(r"^backend=(\w+) elapsed_ms=\d+ frames=(\d+) gpu_frames=(\d+) "
                        r"cuda_planes=(\d+) gl_frames=(\d+) width=(\d+) height=(\d+) ", text, re.M)
    proof = re.findall(r"^(exact_gl_frames|shared_dmabuf_frames)=(.*)$", text, re.M)
    expected = {"software": [], "cuda": [("exact_gl_frames", "240")],
                "cuda-shared": [("shared_dmabuf_frames", "240")]}
    n = "0" if backend == "software" else "240"
    decoder = "cuda" if backend == "cuda-shared" else backend
    return (counts == [(decoder, "240", n, n, n, "3840", "2160")]
            and proof == expected[backend])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--expect-sha256", required=True)
    parser.add_argument("--fixtures-from", type=Path, required=True)
    parser.add_argument("--backend", choices=["software", "cuda", "cuda-shared"], required=True)
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    if checksum(binary) != args.expect_sha256.lower():
        parser.error("diagnostic binary SHA-256 mismatch")
    source = args.fixtures_from.resolve(strict=True)
    if not source.is_dir() or not source.is_relative_to(SCRATCH.resolve()):
        parser.error("fixtures must be a verified local scratch cohort")
    if installed_player_active():
        parser.error("Native oracle deferred while installed MyVid is running")
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    out = Path(tempfile.mkdtemp(prefix="native-oracle-", dir=SCRATCH))
    print("Oracle artifacts:", out, flush=True)
    settings = SimpleNamespace(fixtures_from=source, size="3840x2160", width=3840, height=2160, fps=60, seconds=4)
    env = {k: v for k, v in os.environ.items() if k not in {
        "DISPLAY", "WAYLAND_DISPLAY", "MYVID_NATIVE_AUDIO_SINK", "MYVID_HW_MEMORY_PROFILE",
    }}
    for key in ("MYVID_TEST_CUDA_GL", "MYVID_TEST_CUDA_EXACT", "MYVID_TEST_CUDA_DRIVER", "MYVID_TEST_CUDA_SHARED"):
        env.pop(key, None)
    decoder = "cuda" if args.backend == "cuda-shared" else args.backend
    if decoder == "cuda":
        env.update(MYVID_TEST_CUDA_GL="1", MYVID_TEST_CUDA_EXACT="1")
    if args.backend == "cuda-shared":
        env.update(MYVID_TEST_CUDA_SHARED="1", MYVID_ISOLATED_TEST="1")
    results = {}
    for case in FORMATS:
        clip, media = fixture(out, case, settings)
        if checksum(binary) != args.expect_sha256.lower():
            parser.error("decoder changed before playback")
        if installed_player_active():
            parser.error("installed MyVid opened; no further decoder cases")
        log = out / f"{case}.log"
        with log.open("wb") as stdout:
            proc = subprocess.Popen([str(binary), str(clip), "--" + decoder], env=env,
                                    stdout=stdout, stderr=subprocess.STDOUT)
            try:
                deadline = time.monotonic() + 90
                while (status := proc.poll()) is None:
                    if installed_player_active() or time.monotonic() >= deadline:
                        status = "user active or timeout"
                        break
                    time.sleep(.5)
            finally:
                terminate(proc)
        text = log.read_text(errors="replace")
        passed = (status == 0 and valid_receipt(text, args.backend)
                  and checksum(binary) == args.expect_sha256.lower() and checksum(clip) == media["sha256"])
        result = {"passed": passed, "status": status, "backend": args.backend,
                  "decoder_sha256": args.expect_sha256.lower(), "fixture": media}
        results[case] = result
        print(json.dumps({case: result}), flush=True)
        # Preserve the failed receipt, but do not launch another codec on a
        # busy host, timed-out driver, unsupported route or changed fixture.
        if not passed:
            break
    (out / "results.json").write_text(json.dumps(results, indent=2) + "\n")
    return int(not all(r["passed"] for r in results.values()))


if __name__ == "__main__":
    raise SystemExit(main())
