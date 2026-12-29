#!/usr/bin/env python3
"""Exercise the visible explicit-restart button with a nonresumable HTTP stream."""
import argparse, http.server, os, pathlib, subprocess, tempfile, threading, time

root = pathlib.Path(__file__).resolve().parents[1]
p = argparse.ArgumentParser(description=__doc__)
p.add_argument("--binary", type=pathlib.Path, default=root/"build/qa/myvid")
args = p.parse_args()
(root/".tmp").mkdir(exist_ok=True)

with tempfile.TemporaryDirectory(prefix="recovery-ui-", dir=root/".tmp") as d:
    path = pathlib.Path(d)
    fixture = path/"movie.ts"
    subprocess.run(["ffmpeg","-nostdin","-hide_banner","-loglevel","error",
                    "-f","lavfi","-i","testsrc2=size=320x180:rate=24",
                    "-f","lavfi","-i","sine=frequency=440:sample_rate=48000",
                    "-t","9","-c:v","libx264","-preset","ultrafast","-threads","1",
                    "-c:a","aac","-f","mpegts",str(fixture)],check=True)
    data=fixture.read_bytes()
    gate=path/"cut"
    requests=[]
    lock=threading.Lock()
    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self,*_): pass
        def do_GET(self):
            with lock:
                requests.append(self.headers.get("Range"))
                attempt=len(requests)
            if attempt>2 or self.headers.get("Range"):
                self.send_error(502)
                return
            self.send_response(200)
            self.send_header("Content-Type","video/mp2t")
            self.send_header("Transfer-Encoding","chunked")
            self.end_headers()
            limit=len(data) if attempt==2 else len(data)*2//3
            try:
                for i in range(0,limit,32768):
                    chunk=data[i:min(i+32768,limit)]
                    self.wfile.write(f"{len(chunk):x}\r\n".encode()+chunk+b"\r\n")
                self.wfile.flush()
                if attempt==1:
                    deadline=time.monotonic()+12
                    while not gate.exists() and time.monotonic()<deadline:time.sleep(.02)
                else:self.wfile.write(b"0\r\n\r\n")
            except (BrokenPipeError,ConnectionResetError):pass
    server=http.server.ThreadingHTTPServer(("127.0.0.1",0),Handler)
    thread=threading.Thread(target=server.serve_forever,daemon=True);thread.start()
    env=dict(os.environ,LIBGL_ALWAYS_SOFTWARE="1",MYVID_HWDEC="software",MYVID_RECOVERY_GATE=str(gate))
    mesa=pathlib.Path("/usr/share/glvnd/egl_vendor.d/50_mesa.json")
    if mesa.exists():env["__EGL_VENDOR_LIBRARY_FILENAMES"]=str(mesa)
    try:
        subprocess.run([str(root/"tests/sandbox.sh"),"wayland",str(args.binary.resolve()),"--self-test",f"http://127.0.0.1:{server.server_port}/movie.ts"],env=env,timeout=25,check=True)
        assert requests==[None,None],requests
    finally:
        server.shutdown();server.server_close();thread.join()
