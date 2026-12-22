#!/usr/bin/env python3
"""Native transport tests: archive integrity, remote probing and retry."""
import http.server
import os
from pathlib import Path
import subprocess
import tempfile
import threading
import zipfile

ROOT=Path(__file__).resolve().parents[1]
(ROOT/".tmp").mkdir(exist_ok=True)
with tempfile.TemporaryDirectory(dir=ROOT/".tmp") as d:
    tmp=Path(d)
    harness=tmp/"transport.rs"
    harness.write_text(f'''#[path="{ROOT}/src/transport.rs"] mod transport;
fn main() {{
 let args:Vec<_>=std::env::args().collect();
 let root=std::path::Path::new(&args[2]);
 if args[1].starts_with("http") {{
  let (_,zip)=transport::remote_info(&args[1]);assert!(zip);
  transport::download(&args[1],&root.join("remote.zip")).unwrap();
 }}
 let path=if args[1].starts_with("http"){{root.join("remote.zip")}}else{{args[1].clone().into()}};
 for (name,path) in transport::extract(&path,&root.join("out"),0).unwrap(){{println!("{{name}}\\t{{}}",path.display());}}
}}''')
    binary=tmp/"transport"
    subprocess.run(["rustc","--edition=2021",str(harness),"-o",str(binary)],check=True)
    payload=bytes(range(256))*32768
    with zipfile.ZipFile(tmp/"inner.zip","w",zipfile.ZIP_DEFLATED) as z:z.writestr("clip.mkv",payload)
    with zipfile.ZipFile(tmp/"outer.zip","w") as z:z.write(tmp/"inner.zip","nested.zip")
    def verify(source):
        result=subprocess.check_output([str(binary),str(source),str(tmp)],text=True)
        name,path=result.strip().split("\t")
        assert name=="clip.mkv" and Path(path).read_bytes()==payload
    verify(tmp/"outer.zip")
    print("PASS native nested ZIP byte integrity")
    data=(tmp/"outer.zip").read_bytes()
    class Origin(http.server.BaseHTTPRequestHandler):
        calls=0
        def log_message(self,*_):pass
        def do_HEAD(self):
            self.send_response(200);self.send_header("Content-Type","application/zip");self.send_header("Content-Length",str(len(data)));self.end_headers()
        def do_GET(self):
            type(self).calls+=1
            self.do_HEAD()
            self.wfile.write(data[:100] if self.calls==1 else data)
    server=http.server.ThreadingHTTPServer(("127.0.0.1",0),Origin)
    threading.Thread(target=server.serve_forever,daemon=True).start()
    try:
        verify(f"http://127.0.0.1:{server.server_port}/download")
        assert Origin.calls==2
        print("PASS native extensionless ZIP and restart recovery")
    finally:server.shutdown()

with tempfile.TemporaryDirectory(dir=ROOT/".tmp") as d:
    import time
    import urllib.request
    tmp=Path(d)
    harness=tmp/"progressive.rs"
    harness.write_text(f'''#[path="{ROOT}/src/transport.rs"] mod transport;
fn main() {{
 let args:Vec<_>=std::env::args().collect();
 let p=transport::progressive(args[1].clone(),args[2].clone().into()).unwrap();
 println!("{{}}",p.url);
 std::thread::sleep(std::time::Duration::from_secs(30));
}}''')
    binary=tmp/"progressive"
    subprocess.run(["rustc","--edition=2021","-Awarnings",str(harness),"-o",str(binary)],check=True)
    data=bytes(range(256))*4096
    class Slow(http.server.BaseHTTPRequestHandler):
        calls=0
        finished=False
        def log_message(self,*_):pass
        def do_GET(self):
            type(self).calls+=1
            self.send_response(200);self.send_header("Content-Length",str(len(data)));self.end_headers()
            for i in range(0,len(data),65536):
                self.wfile.write(data[i:i+65536]);self.wfile.flush();time.sleep(.15)
            type(self).finished=True
    server=http.server.ThreadingHTTPServer(("127.0.0.1",0),Slow)
    threading.Thread(target=server.serve_forever,daemon=True).start()
    p=subprocess.Popen([str(binary),f"http://127.0.0.1:{server.server_port}/media",str(tmp/"cache")],stdout=subprocess.PIPE,text=True)
    try:
        start=time.monotonic();url=p.stdout.readline().strip()
        with urllib.request.urlopen(url,timeout=5) as r:
            assert r.read(65536)==data[:65536]
            assert not Slow.finished
            print(f"PASS progressive first 64 KiB in {(time.monotonic()-start)*1000:.0f} ms before upstream completion")
            assert r.read()==data[65536:]
        req=urllib.request.Request(url,headers={"Range":"bytes=100000-199999"})
        with urllib.request.urlopen(req,timeout=5) as r:
            assert r.status==206 and r.read()==data[100000:200000]
        assert Slow.calls==1
        print("PASS progressive range integrity and single upstream GET")
    finally:p.terminate();p.wait();server.shutdown()
    # Repeat with a truncated first response; readers must see no duplicate prefix.
    class Interrupted(Slow):
        calls=0
        def do_GET(self):
            type(self).calls+=1
            self.send_response(200);self.send_header("Content-Length",str(len(data)));self.end_headers()
            self.wfile.write(data[:131072] if self.calls==1 else data)
    server=http.server.ThreadingHTTPServer(("127.0.0.1",0),Interrupted)
    threading.Thread(target=server.serve_forever,daemon=True).start()
    p=subprocess.Popen([str(binary),f"http://127.0.0.1:{server.server_port}/media",str(tmp/"retry-cache")],stdout=subprocess.PIPE,text=True)
    try:
        with urllib.request.urlopen(p.stdout.readline().strip(),timeout=5) as r:assert r.read()==data
        assert Interrupted.calls==2
        print("PASS progressive restart without duplicate bytes")
    finally:p.terminate();p.wait();server.shutdown()
