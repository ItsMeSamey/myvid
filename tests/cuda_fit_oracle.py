#!/usr/bin/env python3
"""Check fitted CUDA Y/UV pixels; never use this diagnostic for timing."""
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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--expect-sha256", required=True)
    parser.add_argument("--fixtures-from", type=Path, required=True)
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    if checksum(binary) != args.expect_sha256.lower():
        parser.error("diagnostic binary SHA-256 mismatch")
    source = args.fixtures_from.resolve(strict=True)
    if not source.is_dir() or not source.is_relative_to(SCRATCH.resolve()):
        parser.error("fixtures must be a verified local scratch cohort")
    if installed_player_active():
        parser.error("CUDA oracle deferred while installed MyVid is running")
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    out = Path(tempfile.mkdtemp(prefix="fit-oracle-", dir=SCRATCH))
    print("Oracle artifacts:", out, flush=True)
    settings = SimpleNamespace(fixtures_from=source, size="3840x2160", width=3840, height=2160, fps=60, seconds=4)
    env = {k: v for k, v in os.environ.items() if k not in {
        "DISPLAY", "WAYLAND_DISPLAY", "MYVID_NATIVE_AUDIO_SINK", "MYVID_HW_MEMORY_PROFILE",
    }}
    env.update(MYVID_TEST_CUDA_GL="1", MYVID_TEST_FIT="1919x1079", MYVID_TEST_FIT_VERIFY="1")
    expected_samples = {0: 1919 * 1079, 1: 960 * 540 * 2}
    results = {}
    for case in FORMATS:
        clip, media = fixture(out, case, settings)
        if installed_player_active():
            parser.error("installed MyVid opened; no further GPU cases")
        log = out / f"{case}.log"
        with log.open("wb") as stdout:
            proc = subprocess.Popen([str(binary), str(clip), "--cuda"], env=env,
                                    stdout=stdout, stderr=subprocess.STDOUT)
            try:
                deadline = time.monotonic() + 35
                while (status := proc.poll()) is None:
                    if installed_player_active() or time.monotonic() >= deadline:
                        status = "user active or timeout"
                        break
                    time.sleep(.5)
            finally:
                terminate(proc)
        text = log.read_text(errors="replace")
        comparisons = dict((int(i), int(n)) for i, n in re.findall(
            r"^Plane (\d+): (\d+) exact-position samples compared", text, re.M))
        counts = re.search(r"^backend=cuda\b.*?\bframes=(\d+) gpu_frames=(\d+) cuda_planes=(\d+) gl_frames=(\d+)", text, re.M)
        passed = (status == 0 and comparisons == expected_samples and counts is not None
                  and all(int(n) == 240 for n in counts.groups()) and checksum(binary) == args.expect_sha256.lower())
        result = {"passed": passed, "status": status, "compared_samples": comparisons, "fixture": media}
        results[case] = result
        print(json.dumps({case: result}), flush=True)
    (out / "results.json").write_text(json.dumps(results, indent=2) + "\n")
    return int(not all(r["passed"] for r in results.values()))


if __name__ == "__main__":
    raise SystemExit(main())
