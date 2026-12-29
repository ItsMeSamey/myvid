#!/usr/bin/env python3
"""Actual isolated MyVid GUI: queued forward-only cache pressure and restart.

Only synthetic, silent, tiny-frame H264 transported as padded MPEG-TS. The
finite body is generated in RAM; no media file or cache spool is written.
The private server rejects any second GET for the reclaimed row until the
GUI's actual explicit Restart-button action writes its receipt.
"""
import argparse
import http.server
import os
from pathlib import Path
import subprocess
import sys
import threading

ROOT = Path(__file__).resolve().parents[1]
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--binary", type=Path, default=ROOT / "build/qa/myvid")
args = parser.parse_args()
if os.environ.get("MYVID_ISOLATED_TEST") != "1":
    launcher = str(ROOT / "tests/sandbox.sh")
    os.execv(launcher, [launcher, "wayland", sys.executable, *sys.argv])
assert os.environ.get("QT_QPA_PLATFORM") == "wayland"
assert os.environ.get("PULSE_SINK") == "myvid_null"
assert not any(Path(p).exists() for p in ("/dev/dri", "/dev/nvidiactl", "/dev/snd", "/dev/bus/usb"))
assert subprocess.check_output(["pactl", "get-sink-mute", "myvid_null"], text=True).strip() == "Mute: yes"
receipt = Path(os.environ["TMPDIR"]).resolve() / "myvid-cache-pressure-restart"
assert not receipt.exists()
# The video is tiny and cheap to decode; TS padding imposes real compressed
# byte-cache pressure without expensive high-resolution encoding or disk IO.
data = subprocess.check_output([
    "ffmpeg", "-nostdin", "-hide_banner", "-loglevel", "error",
    "-f", "lavfi", "-i", "testsrc2=size=160x96:rate=15", "-t", "20", "-an",
    "-c:v", "libx264", "-preset", "ultrafast", "-threads", "1",
    "-muxrate", "12000000", "-f", "mpegts", "pipe:1",
], timeout=30)
assert 24 * (1 << 20) <= len(data) <= 32 * (1 << 20), len(data)
get_log, rejected = [], []
lock = threading.Lock()


class Origin(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_HEAD(self):
        if self.path not in ("/one.ts", "/two.ts"):
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Type", "video/mp2t")
        self.send_header("Accept-Ranges", "none")
        self.end_headers()

    def do_GET(self):
        with lock:
            marker = receipt.is_file() and receipt.read_bytes() == b"restart-button\n"
            get_log.append((self.path, self.headers.get("Range"), marker))
            expected = [("/one.ts", None, False), ("/two.ts", None, False), ("/one.ts", None, True)]
            good = get_log == expected[:len(get_log)]
            if not good:
                rejected.append(tuple(get_log))
        if not good or self.path not in ("/one.ts", "/two.ts"):
            self.send_error(409)
            return
        # Real forward-only origin: no strong validator, no Content-Length,
        # no byte ranges, with a valid finite chunked response at completion.
        self.send_response(200)
        self.send_header("Content-Type", "video/mp2t")
        self.send_header("Accept-Ranges", "none")
        self.send_header("Transfer-Encoding", "chunked")
        self.end_headers()
        self.connection.settimeout(8)
        try:
            for offset in range(0, len(data), 65536):
                chunk = data[offset:offset + 65536]
                self.wfile.write(f"{len(chunk):x}\r\n".encode("ascii") + chunk + b"\r\n")
            self.wfile.write(b"0\r\n\r\n")
        except (OSError, TimeoutError):
            # Parking/reclaiming the origin deliberately interrupts writes.
            pass


server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Origin)
thread = threading.Thread(target=server.serve_forever, daemon=True)
thread.start()
host = f"http://127.0.0.1:{server.server_port}"
env = dict(os.environ, MYVID_COMPRESSED_CACHE_MIB="16",
           MYVID_PRESSURE_NEXT=f"{host}/two.ts",
           MYVID_PRESSURE_RESTART_RECEIPT=str(receipt),
           MYVID_HWDEC="software", LIBGL_ALWAYS_SOFTWARE="1", LP_NUM_THREADS="1",
           CUDA_VISIBLE_DEVICES="-1", MYVID_VAAPI_RENDER_NODE="/nonexistent")
try:
    subprocess.run([str(args.binary.resolve()), "--self-test", f"{host}/one.ts"],
                   env=env, check=True, timeout=45)
    with lock:
        assert not rejected and get_log == [
            ("/one.ts", None, False), ("/two.ts", None, False), ("/one.ts", None, True),
        ], (get_log, rejected)
    assert receipt.read_bytes() == b"restart-button\n"
    print("CACHE_PRESSURE_QUEUE PASS real GET sequence, frozen reselect, explicit restart", flush=True)
finally:
    server.shutdown()
    server.server_close()
    thread.join(timeout=3)
