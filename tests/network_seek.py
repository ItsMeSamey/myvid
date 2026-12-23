#!/usr/bin/env python3
"""Exact displayed seek receipts on a finite validator-backed progressive MP4."""
import argparse, http.server, json, os, pathlib, re, subprocess, sys, tempfile, threading, time
sys.dont_write_bytecode = True
from performance import SCRATCH, checksum, installed_player_active, isolated_environment, terminate

def main():
    ap=argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--binary",type=pathlib.Path,required=True)
    ap.add_argument("--source",type=pathlib.Path,required=True)
    ap.add_argument("--backend",choices=("software","cuda"),default="cuda")
    ap.add_argument("--expect-sha256")
    a=ap.parse_args()
    if a.backend=="cuda" and installed_player_active():
        ap.error("active installed player; defer")
    env=isolated_environment()
    binary=a.binary.resolve(strict=True);digest=checksum(binary)
    if binary==pathlib.Path("/usr/bin/myvid").resolve():ap.error("use a privately extracted exact package")
    if a.expect_sha256 and digest!=a.expect_sha256:ap.error("binary SHA mismatch")
    source=a.source.resolve(strict=True)
    if not source.is_relative_to(SCRATCH.resolve()):ap.error("fixture must live inside private .tmp")
    size=source.stat().st_size
    log=[];lock=threading.Lock()
    class Origin(http.server.BaseHTTPRequestHandler):
        protocol_version="HTTP/1.1"
        def log_message(self,*_):pass
        def do_HEAD(self):self.respond(False)
        def do_GET(self):self.respond(True)
        def respond(self,body):
            start,end,status=0,size-1,200
            if self.headers.get("Range"):
                m=re.fullmatch(r"bytes=(\d+)-(\d*)",self.headers["Range"])
                if not m:self.send_error(416);return
                start=int(m[1]);end=min(end,int(m[2])) if m[2] else end
                if start>end:self.send_error(416);return
                status=206
            self.send_response(status)
            self.send_header("Content-Type","video/mp4")
            self.send_header("Content-Length",str(end-start+1))
            self.send_header("Accept-Ranges","bytes")
            self.send_header("ETag",'"myvid-exact-seek-fixture"')
            if status==206:self.send_header("Content-Range",f"bytes {start}-{end}/{size}")
            self.end_headers()
            with lock:log.append((self.command,start,end,self.headers.get("If-Range")))
            if body:
                try:
                    with source.open("rb") as f:
                        f.seek(start);remaining=end-start+1
                        while remaining:
                            data=f.read(min(65536,remaining));self.wfile.write(data);remaining-=len(data)
                except (BrokenPipeError,ConnectionResetError):pass
    server=http.server.ThreadingHTTPServer(("127.0.0.1",0),Origin);server.daemon_threads=True
    thread=threading.Thread(target=server.serve_forever,daemon=True);thread.start()
    folder=pathlib.Path(tempfile.mkdtemp(prefix="network-seek-",dir=SCRATCH));path=folder/"player.log"
    env.update(MYVID_SEEK_TEST="1",MYVID_HWDEC=a.backend,MYVID_TEST_NO_PREFS="1",MYVID_QUIET_TEST="1")
    try:
        with path.open("wb") as out:
            proc=subprocess.Popen([str(binary),"--self-test",f"http://127.0.0.1:{server.server_port}/fixture.mp4"],env=env,stdout=out,stderr=subprocess.STDOUT)
            try:
                deadline=time.monotonic()+45
                while proc.poll() is None:
                    if a.backend=="cuda" and installed_player_active():raise RuntimeError("installed player opened; abort private test")
                    if time.monotonic()>deadline:raise RuntimeError("timeout")
                    time.sleep(.25)
                status=proc.returncode
            finally:terminate(proc)
        rows=[json.loads(l.removeprefix("MYVID_SEEK_JSON ")) for l in path.read_text(errors="replace").splitlines() if l.startswith("MYVID_SEEK_JSON ")]
        seeks=[r for r in rows if r["kind"] in ("paused","scrub")]
        result={"status":status,"source_bytes":size,"records":rows,"origin_requests":log,"log":str(path),"sha256":digest}
        print(json.dumps(result))
        assert status==0 and rows[-1]=={"kind":"complete","lifecycle":"hide-show"} and len(seeks)==6
        for r in seeks:assert abs(r["pts"]-r["target"])<=1/60+.002 and r["backend"]==a.backend and r["epoch"]>r["previous_epoch"]
        assert checksum(binary)==digest
    finally:server.shutdown();thread.join();server.server_close()
if __name__=="__main__":main()
