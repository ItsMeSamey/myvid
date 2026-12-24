#!/usr/bin/env python3
"""Isolated selected-source queue: no eager GET; late archive members stay adjacent."""
import http.server
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import threading
import time
import zipfile

ROOT = Path(__file__).resolve().parents[1]
(ROOT / ".tmp").mkdir(exist_ok=True)
if os.environ.get("MYVID_ISOLATED_TEST") != "1":
    launcher = str(ROOT / "tests/sandbox.sh")
    os.execv(launcher, [launcher, "wayland", sys.executable, *sys.argv])
BINARY = Path(os.environ.get("MYVID_TEST_BIN", str(ROOT / "build/myvid")))

with tempfile.TemporaryDirectory(dir=ROOT / ".tmp") as directory:
    tmp = Path(directory)
    clip = tmp / "sample.mkv"
    subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-y",
        "-f", "lavfi", "-i", "testsrc2=size=64x48:rate=10",
        "-t", "10", "-an", "-c:v", "libx264", "-threads", "1",
        "-preset", "ultrafast", str(clip)], check=True)
    media = clip.read_bytes()
    archive = tmp / "collection.zip"
    with zipfile.ZipFile(archive, "w", zipfile.ZIP_STORED) as z:
        z.writestr("first.mkv", media)
        z.writestr("second.mkv", media)
        # Make the second member physically delayed even when libarchive
        # requests lookahead into the next local header.
        split = z.getinfo("second.mkv").header_offset + 128
    body = archive.read_bytes()
    release = threading.Event()
    cancelled_origin = threading.Event()
    requests = []
    class Origin(http.server.BaseHTTPRequestHandler):
        def log_message(self, *_): pass
        def do_HEAD(self):
            requests.append(("HEAD", self.path))
            self.send_response(200)
            self.send_header("Content-Type", "application/octet-stream")
            self.send_header("Accept-Ranges", "none")
            self.send_header("Content-Length", str(len(body if self.path == "/archive" else media)))
            self.end_headers()
        def do_GET(self):
            requests.append(("GET", self.path))
            assert not self.headers.get("Range"), "unexpected second or sparse origin request"
            payload = body if self.path == "/archive" else media
            self.send_response(200)
            self.send_header("Content-Type", "application/octet-stream")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            try:
                if self.path == "/archive":
                    self.wfile.write(payload[:split]); self.wfile.flush()
                    assert release.wait(20), "archive continuation not released"
                    self.wfile.write(payload[split:])
                elif self.path == "/stall":
                    # The selected origin starts but never completes its
                    # signature. A later selection must close it, not wait
                    # for the origin's ordinary 30-second inactivity timeout.
                    self.wfile.write(payload[:1]); self.wfile.flush()
                    self.connection.settimeout(6)
                    if self.connection.recv(1) == b"":
                        cancelled_origin.set()
                else:
                    self.wfile.write(payload)
            except (BrokenPipeError, ConnectionResetError): pass
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Origin)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    host = f"http://127.0.0.1:{server.server_port}"
    with (tmp / "player.log").open("w") as log:
        p = subprocess.Popen([str(BINARY), str(clip)],
            env={**os.environ, "MYVID_TEST_LAZY_QUEUE": "1", "MYVID_TEST_FIRST_PASTE": "1"},
            stdout=log, stderr=log)
        service = f"org.mpris.MediaPlayer2.myvid.instance{p.pid}"
        base = ["gdbus", "call", "--session", "--timeout", "2", "--dest", service,
            "--object-path", "/org/mpris/MediaPlayer2", "--method"]
        def call(method, *args):
            return subprocess.check_output(base + [method, *args], text=True,
                stderr=subprocess.DEVNULL, timeout=3)
        def stats():
            return dict(re.findall(r"'([^']+)': <(?:u?int64 |double )?'?([^>']*)'?>",
                call("org.myvid.Diagnostics.GetPlaybackStats")))
        def wait(predicate, seconds=12):
            until = time.monotonic() + seconds
            last = {}
            while time.monotonic() < until:
                assert p.poll() is None
                try:
                    last = stats()
                    if predicate(last): return last
                except (subprocess.CalledProcessError, subprocess.TimeoutExpired):
                    pass
                time.sleep(.04)
            raise AssertionError((last, requests, (tmp / "player.log").read_text()))
        def num(stats, key): return float(stats.get(key) or 0)
        try:
            initial = wait(lambda s: num(s, "unique-swaps") > 1)
            call("org.mpris.MediaPlayer2.Player.Pause")
            urls = f"['{host}/archive', '{host}/future', '{host}/archive']"
            call("org.myvid.Queue.Enqueue", urls)
            wait(lambda s: s.get("first-paste-queue-count") == "3")
            assert not requests, requests  # no HEAD or GET for untouched rows
            call("org.mpris.MediaPlayer2.Player.Next")
            first = wait(lambda s: s.get("serial") != initial.get("serial")
                and num(s, "unique-swaps") >= num(initial, "unique-swaps") + 2
                and num(s, "time-pos") > .2)
            assert requests == [("HEAD", "/archive"), ("GET", "/archive")], requests
            # Explicit next must resolve the still-unadmitted future source,
            # even though the preceding archive worker is deliberately stalled.
            call("org.mpris.MediaPlayer2.Player.Next")
            future = wait(lambda s: s.get("serial") != first.get("serial")
                and num(s, "unique-swaps") >= num(first, "unique-swaps") + 2
                and num(s, "time-pos") > .2)
            assert requests == [("HEAD", "/archive"), ("GET", "/archive"),
                                ("HEAD", "/future"), ("GET", "/future")], requests
            release.set()
            expanded = wait(lambda s: s.get("first-paste-queue-count") == "4"
                and s.get("serial") == future.get("serial"))
            # Late archive member did not reopen or replace the currently
            # playing future file. Going previous now selects that member.
            call("org.mpris.MediaPlayer2.Player.Previous")
            wait(lambda s: s.get("serial") != expanded.get("serial")
                and num(s, "unique-swaps") >= num(expanded, "unique-swaps") + 2)
            assert len(requests) == 4, requests
            # A future unresolved row must be selected by the normal EOF
            # path, not merely by explicit Next.
            call("org.myvid.Queue.Enqueue", f"['{host}/eof']")
            wait(lambda s: s.get("first-paste-queue-count") == "5")
            assert len(requests) == 4, requests
            call("org.mpris.MediaPlayer2.Player.Next")  # existing future
            eof = wait(lambda s: ("GET", "/eof") in requests and num(s, "time-pos") > .2, seconds=20)
            assert requests[-2:] == [("HEAD", "/eof"), ("GET", "/eof")], requests
            # Cancel a pending selection before its prefix is available.
            call("org.myvid.Queue.Enqueue", f"['{host}/stall', '{host}/cancel-next']")
            wait(lambda s: s.get("first-paste-queue-count") == "7")
            assert ("GET", "/stall") not in requests and ("GET", "/cancel-next") not in requests
            call("org.mpris.MediaPlayer2.Player.Next")
            wait(lambda s: ("GET", "/stall") in requests and s.get("serial") != eof.get("serial"))
            call("org.mpris.MediaPlayer2.Player.Next")
            wait(lambda s: ("GET", "/cancel-next") in requests and num(s, "time-pos") > .2)
            assert cancelled_origin.wait(6), "superseded selected GET remained active"
            assert requests.count(("GET", "/stall")) == 1
            assert requests.count(("GET", "/cancel-next")) == 1
            print("LAZY_QUEUE PASS no eager requests; independent selection; adjacent late member; EOF; cancellation", flush=True)
        finally:
            release.set()
            if p.poll() is None:
                p.terminate()
                try: p.wait(timeout=3)
                except subprocess.TimeoutExpired: p.kill(); p.wait()
            server.shutdown()
            server.server_close()
            thread.join()
