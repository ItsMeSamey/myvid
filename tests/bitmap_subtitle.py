#!/usr/bin/env python3
"""Render a real, generated PGS subtitle in the production Qt player."""
from pathlib import Path
import os
import struct
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parent.parent
BINARY = Path(os.environ.get("MYVID_TEST_BINARY", ROOT / "build/qa/myvid")).resolve()


def pgs(path):
    def seg(pts, kind, payload=b""):
        return b"PG" + struct.pack(">IIBH", pts, pts, kind, len(payload)) + payload

    def words(*values):
        return struct.pack(">" + "H" * len(values), *values)

    width, height, x, y = 160, 38, 240, 256

    def composition(sequence, state, obj=b""):
        return words(640, 360) + bytes([0x10]) + words(sequence) + bytes(
            [state, 0, 0, bool(obj)]
        ) + obj

    obj = words(0) + bytes([0, 0]) + words(x, y)
    window = bytes([1, 0]) + words(x, y, width, height)
    palette = bytes([0, 0, 0, 16, 128, 128, 0, 1, 235, 128, 128, 255, 2, 81, 240, 90, 255])
    raster = bytearray()
    for row in range(height):
        raster += (
            bytes([2]) * width if row < 5 or row >= height - 5
            else bytes([2]) * 5 + bytes([1]) * (width - 10) + bytes([2]) * 5
        ) + b"\0\0"
    plane = words(width, height) + raster
    pixels = words(0) + bytes([0, 0xC0]) + len(plane).to_bytes(3, "big") + plane
    start, end = 9000, 610000
    path.write_bytes(
        seg(start, 0x16, composition(0, 0x80, obj)) + seg(start, 0x17, window)
        + seg(start, 0x14, palette) + seg(start, 0x15, pixels) + seg(start, 0x80)
        + seg(end, 0x16, composition(1, 0)) + seg(end, 0x80)
    )


def main():
    scratch = ROOT / ".tmp"
    scratch.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=scratch, prefix="bitmap-subtitle.") as directory:
        temp = Path(directory)
        subtitle, source, frame = (temp / name for name in ("cue.sup", "fixture.mkv", "frame.png"))
        pgs(subtitle)
        subprocess.run([
            "ffmpeg", "-nostdin", "-v", "error", "-y",
            "-f", "lavfi", "-i", "color=c=blue:s=640x360:r=24",
            "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000",
            "-i", str(subtitle), "-map", "0:v", "-map", "1:a", "-map", "2:s",
            "-c:v", "libx264", "-preset", "ultrafast", "-c:a", "aac", "-c:s", "copy",
            "-t", "8", str(source),
        ], check=True)
        result = subprocess.run(
            [str(ROOT / "tests/sandbox.sh"), "wayland", str(BINARY), "--self-test", str(source)],
            env={**os.environ, "MYVID_HWDEC": "software", "MYVID_TEST_FRAME": str(frame)},
            capture_output=True, text=True, timeout=45,
        )
        if result.returncode or "SELFTEST 1" not in result.stderr:
            raise AssertionError(result.stderr)
        width, height = struct.unpack(">II", frame.read_bytes()[16:24])
        data = subprocess.check_output([
            "ffmpeg", "-nostdin", "-v", "error", "-i", str(frame),
            "-f", "rawvideo", "-pix_fmt", "rgb24", "-",
        ])
        assert len(data) == width * height * 3
        left, top, right, bottom, count = width, height, 0, 0, 0
        for i in range(0, len(data), 3):
            low = min(data[i:i + 3])
            if low <= 210 or max(data[i:i + 3]) - low >= 30:
                continue
            y, x = divmod(i // 3, width)
            left, right = min(left, x), max(right, x)
            top, bottom = min(top, y), max(bottom, y)
            count += 1
        scale = min(width / 640, height / 360)
        dx, dy = (width - 640 * scale) / 2, (height - 360 * scale) / 2
        expected = (dx + 245 * scale, dy + 261 * scale, dx + 395 * scale - 1, dy + 289 * scale - 1)
        box = (left, top, right, bottom)
        assert count > 0.8 * 150 * 28 * scale**2 and all(
            abs(actual - wanted) < 4 for actual, wanted in zip(box, expected)
        ), (count, box, expected)
        print(f"Production Qt PGS bitmap: {count} white pixels within {box}")


if __name__ == "__main__":
    main()
