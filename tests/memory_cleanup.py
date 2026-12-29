#!/usr/bin/env python3
"""Check production texture ownership on a real, isolated Wayland session."""
from pathlib import Path
import os
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parent.parent
BIN = Path(os.environ.get("MYVID_TEST_BINARY", ROOT / "build/qa/myvid")).resolve()


def main():
    scratch = ROOT / ".tmp"
    scratch.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=scratch, prefix="memory-release.") as path:
        source = Path(path) / "fixture.mkv"
        subprocess.run([
            "ffmpeg", "-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i",
            "testsrc2=size=320x180:rate=24", "-f", "lavfi", "-i",
            "sine=frequency=440:sample_rate=48000", "-t", "4", "-c:v", "libx264",
            "-preset", "ultrafast", "-c:a", "aac", str(source),
        ], check=True)
        result = subprocess.run(
            [str(ROOT / "tests/sandbox.sh"), "wayland", str(BIN), "--self-test", str(source)],
            env={**os.environ, "MYVID_HWDEC": "software", "MYVID_MEMORY_TEST": "1"},
            capture_output=True, text=True, timeout=35,
        )
        expected = "MEMORY_SELFTEST retained_pause=1 retained_eof=1 reclaimed_stop=1"
        if result.returncode or expected not in result.stderr:
            raise AssertionError(result.stderr)
        print(expected)


if __name__ == "__main__":
    main()
