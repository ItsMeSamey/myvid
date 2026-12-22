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
