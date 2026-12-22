import http.client
import io
import http.server
import select
import subprocess
import tempfile
import threading
import urllib.error
import urllib.request
import zipfile
from pathlib import Path

root=Path(__file__).resolve().parents[1]
(root/".tmp").mkdir(exist_ok=True)
with tempfile.TemporaryDirectory(dir=root/".tmp") as directory:
    d=Path(directory)
    h=d/"harness.rs"
    h.write_text(f'''
    #[path="{root}/src/transport.rs"] mod transport;
    use std::io::Read;
    fn main() {{
        let args:Vec<_>=std::env::args().collect();
        let stop=std::sync::atomic::AtomicBool::new(false);
        let mut streams=Vec::new();
        let out=transport::extract_remote_with_preview(
            &args[1], std::path::Path::new(&args[2]), &stop, 16<<20, std::sync::Arc::new(()),
            |name,_| {{
                assert_eq!(args.get(3).map(String::as_str),Some("unknown"));
                println!("complete {{name}}");
                Ok(())
            }},
            |event| {{
                use transport::ZipPreviewEvent::*;
                match event {{
                    Started {{name,stream}} => {{println!("start {{name}} {{}}",stream.url);streams.push(stream);}},
                    Verified {{url,path}} => println!("verified {{url}} {{}}",path.display()),
                    Revoked {{url}} => println!("revoked {{url}}"),
                }}
                Ok(())
            }});
        println!("done {{}}",out.is_ok());
        let mut keep=[0]; let _=std::io::stdin().read(&mut keep);
    }}
    ''')
    pbin=d/"harness"
    subprocess.run(["rustc","--edition=2021","-Awarnings",h,"-o",pbin],check=True)
    sample=bytes(range(256))*40960
    archive=d/"example.zip"
    with zipfile.ZipFile(archive,"w") as z:z.writestr("member.mkv",sample)
    pristine=archive.read_bytes()
    where=pristine.index(sample)
    payload=pristine
    feed=threading.Event()
    class Origin(http.server.BaseHTTPRequestHandler):
        calls=0
        def log_message(self,*_):pass
        def do_GET(self):
            type(self).calls+=1
            self.send_response(200);self.send_header("Content-Length",str(len(payload)));self.end_headers()
            try:
                self.wfile.write(payload[:where+(128<<10)])
                self.wfile.flush()
                if feed.wait(5):self.wfile.write(payload[where+(128<<10):])
            except (BrokenPipeError,ConnectionResetError):pass
    server=http.server.ThreadingHTTPServer(("127.0.0.1",0),Origin)
    threading.Thread(target=server.serve_forever,daemon=True).start()
    origin=f"http://127.0.0.1:{server.server_port}/one.zip"
    try:
        for corrupted in (False,True):
            feed.clear()
            if corrupted:
                damaged=bytearray(pristine)
                damaged[where+len(sample)-16]^=1
                payload=bytes(damaged)
            p=subprocess.Popen([pbin,origin,d/("bad" if corrupted else "good")],
                               stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True)
            try:
                assert select.select([p.stdout],[],[],3)[0],"preview waited for entry completion"
                status,name,url=p.stdout.readline().strip().split()
                assert status=="start" and name=="member.mkv"
                with urllib.request.urlopen(url,timeout=3) as s:
                    assert s.read(65536)==sample[:65536]
                assert not feed.is_set()
                out=d/("bad" if corrupted else "good")/"1.mkv"
                assert out.stat().st_size<(1<<20)
                # Make the latest reader demand the end; this must drive the
                # same sequential ZIP source rather than open another request.
                edge=len(sample)-128
                req=urllib.request.Request(url,headers={"Range":f"bytes={edge}-"})
                feed.set()
                with urllib.request.urlopen(req,timeout=5) as s:
                    assert s.status==206
                    if corrupted:
                        try:s.read()
                        except http.client.IncompleteRead:pass
                        else:raise AssertionError("corrupt member produced complete HTTP body")
                    else:assert s.read()==sample[edge:]
                event=p.stdout.readline().strip().split()
                assert event[0]==("revoked" if corrupted else "verified") and event[1]==url
                assert p.stdout.readline().strip()=="done "+("false" if corrupted else "true")
                if corrupted:
                    assert not out.exists()
                    try:urllib.request.urlopen(url,timeout=2).read()
                    except urllib.error.HTTPError as error:assert error.code==502
                    else:raise AssertionError("revoked stream accepted new reader")
                else:assert out.read_bytes()==sample
                print("PASS early byte delivery, one GET, bounded identical spool and "+event[0]+" exact URL")
            finally:
                p.stdin.close()
                p.wait(timeout=3)
        assert Origin.calls==2
        class Unseekable(io.BytesIO):
            def seek(self, *args): raise io.UnsupportedOperation("seek")
            def seekable(self): return False
        material=Unseekable()
        with zipfile.ZipFile(material,"w") as z:z.writestr("member.mkv",sample)
        payload=material.getvalue()
        feed.clear()
        where=payload.index(sample)
        q=subprocess.Popen([pbin,origin,d/"unknown","unknown"],
                           stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True)
        try:
            assert not select.select([q.stdout],[],[],.3)[0],"unknown ZIP size was previewed"
            feed.set()
            assert q.stdout.readline().strip()=="complete member.mkv"
            assert q.stdout.readline().strip()=="done true"
            assert (d/"unknown"/"1.mkv").read_bytes()==sample and Origin.calls==3
            print("PASS data-descriptor/unknown length member stays CRC-first")
        finally:
            q.stdin.close()
            q.wait(timeout=3)
    finally:
        feed.set()
        server.shutdown()
