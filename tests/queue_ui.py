#!/usr/bin/env python3
"""Check the real URL popup and external URL invocation on private Wayland."""
import argparse
import functools
import http.server
import os
import pathlib
import subprocess
import tempfile
import threading

root = pathlib.Path(__file__).resolve().parents[1]
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--binary", type=pathlib.Path, default=root / "build/qa/myvid")
args = parser.parse_args()
binary = args.binary.resolve()
(root / ".tmp").mkdir(exist_ok=True)

class QuietHandler(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *args):
        pass

with tempfile.TemporaryDirectory(prefix="queue-ui-", dir=root / ".tmp") as directory:
    fixture = pathlib.Path(directory) / "source.mp4"
    subprocess.run(
        ["ffmpeg", "-nostdin", "-hide_banner", "-loglevel", "error",
         "-f", "lavfi", "-i", "testsrc2=size=320x180:rate=24",
         "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000",
         "-t", "12", "-c:v", "libx264", "-preset", "ultrafast",
         "-threads", "1", "-c:a", "aac", "-movflags", "+faststart", str(fixture)],
        check=True,
    )
    handler = functools.partial(QuietHandler, directory=directory)
    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        env = dict(os.environ, LIBGL_ALWAYS_SOFTWARE="1", MYVID_HWDEC="software",
                   MYVID_QUEUE_TEST_URL=f"http://127.0.0.1:{server.server_port}/source.mp4")
        mesa = pathlib.Path("/usr/share/glvnd/egl_vendor.d/50_mesa.json")
        if mesa.is_file():
            env["__EGL_VENDOR_LIBRARY_FILENAMES"] = str(mesa)
        try:
            for extra in ({}, {"MYVID_QUEUE_FIRST_TEST": "1"}):
                subprocess.run([str(root / "tests/sandbox.sh"), "wayland", str(binary),
                                "--self-test", str(fixture)], env={**env, **extra}, check=True, timeout=30)
        finally:
            server.shutdown()
            thread.join()
