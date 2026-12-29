#!/usr/bin/env python3
"""Run the actual Qt local-drop / URL-paste archive path with original silent fixtures."""
import http.server
import io
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import threading
import zipfile
import zlib

ROOT = Path(__file__).resolve().parents[1]
(ROOT / ".tmp").mkdir(exist_ok=True)
if os.environ.get("MYVID_ISOLATED_TEST") != "1":
    launcher = str(ROOT / "tests/sandbox.sh")
    os.execv(launcher, [launcher, "wayland", sys.executable, *sys.argv])
BINARY = Path(os.environ.get("MYVID_TEST_BIN", str(ROOT / "build/qa/myvid")))

def stored_rar(entries):
    def header(kind, flags, body):
        data = struct.pack("<BHH", kind, flags, 7 + len(body)) + body
        return struct.pack("<H", zlib.crc32(data) & 65535) + data
    out = bytearray(b"Rar!\x1a\x07\x00" + header(0x73, 0, b"\0" * 6))
    for name, data in entries:
        out += header(0x74, 0x8000, struct.pack(
            "<IIBIIBBHI", len(data), len(data), 3, zlib.crc32(data),
            0, 20, 0x30, len(name), 0o100644) + name) + data
    out += header(0x7b, 0, b"")
    return bytes(out)

def run(source):
    result = subprocess.run([str(BINARY), "--self-test", str(source)],
        env={**os.environ, "MYVID_ARCHIVE_DISPATCH_TEST": "1"},
        capture_output=True, text=True, timeout=15)
    print(result.stderr.strip(), flush=True)
    assert result.returncode == 0 and "ARCHIVE_DISPATCH PASS" in result.stderr, result.stderr

with tempfile.TemporaryDirectory(dir=ROOT / ".tmp") as temp:
    tmp = Path(temp)
    clip = tmp / "fixture.mkv"
    subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-y",
        "-f", "lavfi", "-i", "testsrc2=size=64x48:rate=10",
        "-t", "4", "-an", "-c:v", "libx264", "-threads", "1",
        "-preset", "ultrafast", str(clip)], check=True)
    data = clip.read_bytes()
    # File suffix is intentionally opposite to actual format or a normal
    # media suffix, and both remote objects advertise identical RAR metadata.
    archives = {}
    if os.environ.get("MYVID_ARCHIVE_NESTED_PREVIEW_TEST") != "1":
        zip_path = tmp / "zip-as-mkv.mkv"
        with zipfile.ZipFile(zip_path, "w", zipfile.ZIP_STORED) as archive:
            archive.writestr("first.mkv", data)
            archive.writestr("second.mkv", data)
        rar_path = tmp / "rar-as-zip.zip"
        rar_path.write_bytes(stored_rar([(b"first.mkv", data), (b"second.mkv", data)]))
        run(zip_path)
        run(rar_path)
        archives.update({
            "/zip": zip_path.read_bytes(), "/rar": rar_path.read_bytes(),
            "/opaque": rar_path.read_bytes(), "/movie.mkv": zip_path.read_bytes(),
        })
    # An otherwise preview-eligible video-named outer member is actually
    # a nested container. Its ignored padding crosses the real 8 MiB read-
    # ahead threshold without adding fake playable rows. The original GUI
    # test requires exactly the two inner decodable videos in encounter order.
    padding = bytes(8 << 20)
    nested_zip = io.BytesIO()
    with zipfile.ZipFile(nested_zip, "w", zipfile.ZIP_STORED) as archive:
        archive.writestr("padding.bin", padding)
        archive.writestr("first.mkv", data)
        archive.writestr("second.mkv", data)
    nested_rar = stored_rar([(b"padding.bin", padding), (b"first.mkv", data), (b"second.mkv", data)])
    for label, nested in (("zip", nested_zip.getvalue()), ("rar", nested_rar)):
        assert len(nested) > 8 << 20
        outer = io.BytesIO()
        with zipfile.ZipFile(outer, "w", zipfile.ZIP_STORED) as archive:
            archive.writestr("collection.mkv", nested)
        archives[f"/nested-{label}.mkv"] = outer.getvalue()
    requests = []
    class Origin(http.server.BaseHTTPRequestHandler):
        def log_message(self, *_): pass
        def do_HEAD(self):
            payload = archives[self.path]
            requests.append(("HEAD", self.path, None))
            self.send_response(200)
            if self.path == "/opaque":
                self.send_header("Content-Type", "application/octet-stream")
                self.send_header("Accept-Ranges", "none")
            else:
                self.send_header("Content-Disposition", "attachment; filename=collection.zip")
                self.send_header("Content-Type", "application/x-rar-compressed")
                self.send_header("Accept-Ranges", "bytes")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
        def do_GET(self):
            payload = archives[self.path]
            requested = self.headers.get("Range")
            requests.append(("GET", self.path, requested))
            if requested:
                assert requested == "bytes=0-7"
                self.send_response(206)
                self.send_header("Content-Range", f"bytes 0-7/{len(payload)}")
                payload = payload[:8]
            else:
                self.send_response(200)
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            try: self.wfile.write(payload)
            except (BrokenPipeError, ConnectionResetError): pass
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Origin)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        for name in archives:
            run(f"http://127.0.0.1:{server.server_port}{name}")
            expected = [] if name.endswith(".mkv") else [("HEAD", name, None)]
            expected += [("GET", name, None)]
            assert [r for r in requests if r[1] == name] == expected
    finally:
        server.shutdown()
        server.server_close()
        thread.join()
