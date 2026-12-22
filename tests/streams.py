#!/usr/bin/env python3
"""Local transport integration tests; no external services."""
import hashlib
import http.server
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile
import threading
import time
import urllib.request
import zipfile

ROOT = Path(__file__).resolve().parents[1]
BUN = os.environ.get("MYVID_BUN", str(Path.home() / ".bun/bin/bun"))
(ROOT / ".tmp").mkdir(exist_ok=True)
PAYLOAD = bytes(range(256)) * 32768
class Origin(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_): pass
    def do_HEAD(self):
        self.send_response(200)
        self.send_header("Accept-Ranges", "none")
        self.end_headers()
    def do_GET(self):
        self.send_response(200)
        self.send_header("Accept-Ranges", "none")
        self.send_header("Content-Length", str(len(PAYLOAD)))
        self.end_headers()
        try:
            self.wfile.write(PAYLOAD)
        except (BrokenPipeError, ConnectionResetError):
            pass

def adapter(tmp, *sources):
    return subprocess.Popen([BUN, str(ROOT / "stream.ts"), "normal", *map(str,sources)],
        stdout=subprocess.PIPE, text=True, env={**os.environ,"TMPDIR":str(tmp)})

def next_url(p):
    import select
    assert select.select([p.stdout],[],[],15)[0], "adapter timeout"
    value=json.loads(p.stdout.readline())
    assert "url" in value,value
    return value["url"]

def stop(p):
    p.terminate()
    try: p.wait(timeout=5)
    except subprocess.TimeoutExpired: p.kill(); p.wait()

def read(url):
    with urllib.request.urlopen(url,timeout=20) as response:
        return response.read()

with tempfile.TemporaryDirectory(dir=ROOT/".tmp") as d:
    tmp=Path(d)
    with zipfile.ZipFile(tmp/"inner.zip","w",zipfile.ZIP_DEFLATED) as z:
        z.writestr("clip.mkv",PAYLOAD)
    with zipfile.ZipFile(tmp/"outer.zip","w",zipfile.ZIP_STORED) as z:
        z.write(tmp/"inner.zip","nested/inner.zip")
    p=adapter(tmp,tmp/"outer.zip")
    try:
        assert hashlib.sha256(read(next_url(p))).digest()==hashlib.sha256(PAYLOAD).digest()
        print("PASS nested ZIP byte integrity")
    finally: stop(p)
    server=http.server.ThreadingHTTPServer(("127.0.0.1",0),Origin)
    threading.Thread(target=server.serve_forever,daemon=True).start()
    origin=f"http://127.0.0.1:{server.server_port}/video.mkv"
    p=adapter(tmp,origin)
    try:
        url=next_url(p)
        assert url!=origin, "forward-only origin was not proxied"
        from urllib.parse import urlparse
        u=urlparse(url)
        with socket.socket() as slow:
            slow.setsockopt(socket.SOL_SOCKET,socket.SO_RCVBUF,4096)
            slow.settimeout(5)
            slow.connect((u.hostname,u.port))
            slow.sendall(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            deadline=time.monotonic()+10
            spool=None
            while time.monotonic()<deadline:
                files=list(tmp.glob("restream-spool-*/buffer.bin"))
                if files and files[0].stat().st_size>0:
                    spool=files[0];break
                time.sleep(.1)
            assert spool, "no disk grace spool under backpressure"
            first=spool.stat().st_size
            time.sleep(1.5)
            second=spool.stat().st_size
            assert second>first, (first,second)
            assert second-first<8192,(first,second)
            print(f"PASS forward-only auto detection; grace spool grew {second-first} bytes in 1.5s")
        assert read(url)==PAYLOAD
        print("PASS forward stream byte integrity")
    finally:
        stop(p)
        server.shutdown()

# A finite origin that cannot resume: first GET dies, second starts at zero.
with tempfile.TemporaryDirectory(dir=ROOT/".tmp") as d:
    tmp=Path(d)
    with zipfile.ZipFile(tmp/"inner.zip","w",zipfile.ZIP_STORED) as z:
        z.writestr("episode2.mkv",PAYLOAD)
    with zipfile.ZipFile(tmp/"multi.zip","w",zipfile.ZIP_STORED) as z:
        z.writestr("episode1.mkv",PAYLOAD[:65536])
        z.write(tmp/"inner.zip","nested.zip")
    data=(tmp/"multi.zip").read_bytes()
    class Broken(http.server.BaseHTTPRequestHandler):
        calls=0
        def log_message(self,*_):pass
        def do_HEAD(self):
            self.send_response(200)
            self.send_header("Content-Type","application/zip")
            self.send_header("Content-Length",str(len(data)))
            self.send_header("Accept-Ranges","none")
            self.end_headers()
        def do_GET(self):
            Broken.calls+=1
            assert not self.headers.get("Range")
            self.do_HEAD()
            try:
                self.wfile.write(data[:100000] if Broken.calls==1 else data)
                self.wfile.flush()
                if Broken.calls==1:self.connection.shutdown(socket.SHUT_RDWR)
            except OSError:pass
    server=http.server.ThreadingHTTPServer(("127.0.0.1",0),Broken)
    threading.Thread(target=server.serve_forever,daemon=True).start()
    p=adapter(tmp,f"http://127.0.0.1:{server.server_port}/download")
    try:
        assert read(next_url(p))==PAYLOAD[:65536]
        assert read(next_url(p))==PAYLOAD
        assert Broken.calls==2,Broken.calls
        print("PASS extensionless remote ZIP, multiple entries, nested ZIP and restart recovery")
    finally:
        stop(p);server.shutdown()

# HEAD is not universally supported. Do not consume a one-shot GET as a probe.
with tempfile.TemporaryDirectory(dir=ROOT/".tmp") as d:
    class NoHead(Origin):
        calls=0
        def do_HEAD(self):
            self.send_error(405)
        def do_GET(self):
            NoHead.calls+=1
            super().do_GET()
    server=http.server.ThreadingHTTPServer(("127.0.0.1",0),NoHead)
    threading.Thread(target=server.serve_forever,daemon=True).start()
    origin=f"http://127.0.0.1:{server.server_port}/video.mkv"
    p=adapter(Path(d),origin)
    try:
        url=next_url(p)
        assert url!=origin
        assert NoHead.calls==0
        assert read(url)==PAYLOAD
        assert NoHead.calls==1
        print("PASS HEAD rejected: automatic forward-only fallback, no probe GET")
    finally:
        stop(p);server.shutdown()

# Adaptive manifests must not incur a HEAD request or start a proxy.
class Manifest(http.server.BaseHTTPRequestHandler):
    hits=0
    def log_message(self,*_): pass
    def do_HEAD(self):
        type(self).hits+=1
        time.sleep(3)
        self.send_response(200);self.end_headers()
server=http.server.ThreadingHTTPServer(("127.0.0.1",0),Manifest)
threading.Thread(target=server.serve_forever,daemon=True).start()
try:
    with tempfile.TemporaryDirectory(dir=ROOT/".tmp") as d:
        for ext in ("m3u8","mpd"):
            url=f"http://127.0.0.1:{server.server_port}/stream.{ext}"
            start=time.monotonic();p=adapter(d,url)
            try:
                assert next_url(p)==url
                elapsed=time.monotonic()-start
                assert elapsed<1.0 and Manifest.hits==0,(elapsed,Manifest.hits)
                print(f"PASS {ext} direct startup {elapsed*1000:.0f} ms, zero HEAD requests")
            finally: stop(p)
finally: server.shutdown()
