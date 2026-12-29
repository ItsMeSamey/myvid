#!/usr/bin/env python3
"""Exercise the production Qt/native FFmpeg player against local and HTTP fixtures."""
import http.server
import os
from pathlib import Path
import subprocess
import tempfile
import threading
import socket
import sys
import re
import zipfile
from support.matroska_tail import test_startup

ROOT=Path(__file__).resolve().parents[1]
(ROOT/".tmp").mkdir(exist_ok=True)
if os.environ.get("MYVID_ISOLATED_TEST") != "1":
    mode = "wayland" if os.environ.get("MYVID_VISIBLE_TEST") == "1" else "offscreen"
    launcher = str(ROOT / "tests/sandbox.sh")
    os.execv(launcher, [launcher, mode, sys.executable, *sys.argv])
ENV = dict(os.environ)

BINARY=Path(os.environ.get("MYVID_TEST_BIN",str(ROOT/"build/qa/myvid")))
linkage=subprocess.run(["ldd",str(BINARY)],capture_output=True,text=True,check=True).stdout
assert "libmpv" not in linkage and "not found" not in linkage,linkage

def run(source, count=None, extra=None):
    result=subprocess.run([str(BINARY),"--self-test",str(source)],
                          env={**ENV,**({"MYVID_TEST_PLAYLIST_COUNT":str(count)} if count else {}),**(extra or {})},
                          capture_output=True,text=True,timeout=35)
    print(result.stderr.strip(),flush=True)
    assert result.returncode==0,(source,result.returncode,result.stderr)
    assert "SELFTEST 1" in result.stderr,(source,result.stderr)

with tempfile.TemporaryDirectory(dir=ROOT/".tmp") as d:
    tmp=Path(d)
    (tmp/"clip.srt").write_text("1\n00:00:00,000 --> 00:00:07,000\nmyvid test subtitle\n")
    subprocess.run(["ffmpeg","-hide_banner","-loglevel","error","-y","-f","lavfi","-i",
        "testsrc2=size=1280x720:rate=30","-f","lavfi","-i","sine=frequency=440:sample_rate=48000",
        "-t","8","-c:v","libx264","-preset","ultrafast","-c:a","aac",str(tmp/"clip.mp4")],check=True)
    subprocess.run(["ffmpeg","-hide_banner","-loglevel","error","-y","-i",str(tmp/"clip.mp4"),
        "-i",str(tmp/"clip.srt"),"-map","0","-map","1","-c","copy","-c:s","srt",str(tmp/"embedded.mkv")],check=True)
    subprocess.run(["ffmpeg","-hide_banner","-loglevel","error","-y","-i",str(tmp/"clip.mp4"),
        "-vn","-c:a","copy",str(tmp/"external.mka")],check=True)
    run(tmp/"clip.mp4")
    run(tmp/"embedded.mkv",extra={"MYVID_TEST_EXTERNAL_AUDIO":str(tmp/"external.mka"),
                                    "MYVID_TEST_EXTERNAL_SUB":str(tmp/"clip.srt")})
    with zipfile.ZipFile(tmp/"inner.zip","w",zipfile.ZIP_DEFLATED) as z:
        z.write(tmp/"clip.mp4","clip.mp4")
        z.write(tmp/"clip.srt","clip.en.srt")
    with zipfile.ZipFile(tmp/"outer.zip","w",zipfile.ZIP_STORED) as z:
        z.write(tmp/"inner.zip","nested/inner.zip")
        z.write(tmp/"embedded.mkv","second.mkv")
    run(tmp/"outer.zip",2)
    data=(tmp/"embedded.mkv").read_bytes()
    requests=[]
    reconnect_offsets=[]
    retry_if_range=[]
    etag='"myvid-stable-fixture-v1"'
    class Origin(http.server.BaseHTTPRequestHandler):
        def log_message(self,*_): pass
        def do_HEAD(self):
            self.send_response(200)
            if self.path.startswith("/forward"):self.send_header("Accept-Ranges","none")
            if self.path.startswith("/reconnect"):
                # Some origins omit their range capability from HEAD. Force
                # the native progressive cache, whose resumed GET is bound
                # to the original entity's strong validator.
                self.send_header("Accept-Ranges","none")
                self.send_header("ETag",etag)
            self.send_header("Content-Length",str(len(data)))
            self.end_headers()
        def do_GET(self):
            requests.append(self.path)
            if self.path.startswith("/reconnect"):
                match=re.match(r"bytes=(\d+)-(\d*)",self.headers.get("Range",""))
                start=int(match[1]) if match else 0
                end=min(len(data)-1,int(match[2])) if match and match[2] else len(data)-1
                reconnect_offsets.append(start)
                if start:retry_if_range.append(self.headers.get("If-Range"))
                self.send_response(206 if match else 200)
                self.send_header("Accept-Ranges","bytes")
                self.send_header("ETag",etag)
                self.send_header("Content-Length",str(end-start+1))
                if match:self.send_header("Content-Range",f"bytes {start}-{end}/{len(data)}")
                self.end_headers()
                try:
                    if len(reconnect_offsets)==1:
                        self.wfile.write(data[start:min(end+1,start+1024*1024)])
                        self.wfile.flush()
                        self.connection.shutdown(socket.SHUT_RDWR)
                    else:self.wfile.write(data[start:end+1])
                except (BrokenPipeError,ConnectionResetError,OSError):pass
                return
            self.send_response(200)
            if self.path.startswith("/forward"):self.send_header("Accept-Ranges","none")
            self.send_header("Content-Length",str(len(data)))
            self.end_headers()
            try:self.wfile.write(data)
            except (BrokenPipeError,ConnectionResetError):pass
    server=http.server.ThreadingHTTPServer(("127.0.0.1",0),Origin)
    threading.Thread(target=server.serve_forever,daemon=True).start()
    try:
        base=f"http://127.0.0.1:{server.server_port}"
        run(base+"/direct.mkv")
        run(base+"/forward.mkv")
        assert requests.count("/forward.mkv")==1,requests
        print("PASS one upstream GET for forward-only playback")
        run(base+"/reconnect.mkv")
        assert any(offset>0 for offset in reconnect_offsets),reconnect_offsets
        assert retry_if_range and all(value==etag for value in retry_if_range),retry_if_range
        print("PASS reconnect resumed from a nonzero byte offset with an exact strong validator")
    finally:server.shutdown()
    test_startup(data,run)
