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
 for (name,path) in transport::extract(&path,&root.join(if args[1].starts_with("http"){{"remote-out"}}else{{"local-out"}}),0).unwrap(){{println!("{{name}}\\t{{}}",path.display());}}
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
 use std::io::BufRead;
 for _ in std::io::stdin().lock().lines() {{
    let stats=loop {{ if let Some(s)=p.cache_stats(){{ break s; }} std::thread::yield_now(); }};
    println!("{{}} {{}} {{}} {{}} {{}} {{}} {{}}",stats.allocated_bytes,stats.limit_bytes,
        stats.source_allocated_bytes,stats.source_valid_bytes,stats.cursor,
        stats.interval.map_or(0,|r|r.0), stats.interval.map_or(0,|r|r.1));
 }}
}}''')
    binary=tmp/"progressive"
    subprocess.run(["rustc","--edition=2021","-Awarnings",str(harness),"-o",str(binary)],check=True)
    def stats(p):
        p.stdin.write("stats\n");p.stdin.flush()
        return list(map(int,p.stdout.readline().split()))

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
    p=subprocess.Popen([str(binary),f"http://127.0.0.1:{server.server_port}/media",str(tmp/"cache")],stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True)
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
        changed=False
        requests=[]
        def do_GET(self):
            type(self).calls+=1
            attempt=self.calls
            type(self).requests.append((self.headers.get("Range"),self.headers.get("If-Range")))
            first=131072
            self.send_response(200 if attempt==1 else 206)
            self.send_header("Content-Length",str(len(data) if attempt==1 else len(data)-first))
            self.send_header("ETag",'"replacement"' if attempt>1 and self.changed else '"ExactMedia"')
            if attempt>1:self.send_header("Content-Range",f"bytes {first}-{len(data)-1}/{len(data)}")
            self.end_headers()
            try:self.wfile.write(data[:first] if attempt==1 else data[first:])
            except (BrokenPipeError,ConnectionResetError):pass
    server=http.server.ThreadingHTTPServer(("127.0.0.1",0),Interrupted)
    threading.Thread(target=server.serve_forever,daemon=True).start()
    p=subprocess.Popen([str(binary),f"http://127.0.0.1:{server.server_port}/media",str(tmp/"retry-cache")],stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True)
    try:
        with urllib.request.urlopen(p.stdout.readline().strip(),timeout=5) as r:assert r.read()==data
        assert Interrupted.calls==2
        assert Interrupted.requests==[(None,None),("bytes=131072-",'"ExactMedia"')]
        print("PASS progressive validator-bound range resume without duplicate bytes")
    finally:p.terminate();p.wait();server.shutdown()
    # Even a 206 with an otherwise matching interval cannot change identity.
    class Changed(Interrupted):
        calls=0
        requests=[]
        changed=True
    server=http.server.ThreadingHTTPServer(("127.0.0.1",0),Changed)
    threading.Thread(target=server.serve_forever,daemon=True).start()
    cache=tmp/"changed-cache"
    p=subprocess.Popen([str(binary),f"http://127.0.0.1:{server.server_port}/media",str(cache)],stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True)
    try:
        import http.client
        url=p.stdout.readline().strip()
        try:
            with urllib.request.urlopen(url,timeout=5) as r:r.read()
        except (urllib.error.HTTPError,http.client.IncompleteRead):
            assert Changed.calls==2 and not cache.exists()
            req=urllib.request.Request(url,headers={"Range":"bytes=0-131071"})
            with urllib.request.urlopen(req,timeout=3) as prefix:
                assert prefix.read()==data[:131072]
            assert Changed.calls==2
        else:raise AssertionError("changed representation was accepted")
        print("PASS changed strong validator cannot append to an admitted prefix")
    finally:p.terminate();p.wait();server.shutdown()

    class Prefetch(http.server.BaseHTTPRequestHandler):
        calls=0
        size=100*(1<<20)
        block=bytes(range(256))*256
        def log_message(self,*_):pass
        def do_GET(self):
            type(self).calls+=1
            self.send_response(200);self.send_header("Content-Length",str(self.size));self.end_headers()
            try:
                for _ in range(self.size//len(self.block)):self.wfile.write(self.block)
            except (BrokenPipeError,ConnectionResetError):pass
    server=http.server.ThreadingHTTPServer(("127.0.0.1",0),Prefetch)
    threading.Thread(target=server.serve_forever,daemon=True).start()
    cache=tmp/"prefetch-cache"
    p=subprocess.Popen([str(binary),f"http://127.0.0.1:{server.server_port}/media",str(cache)],stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True)
    try:
        url=p.stdout.readline().strip()
        time.sleep(.08)
        assert Prefetch.calls==0 and stats(p)[2:4]==[0,0] and not cache.exists()
        with urllib.request.urlopen(urllib.request.Request(url,method="HEAD"),timeout=5) as r:
            assert int(r.headers["Content-Length"])==Prefetch.size
        limit=96*(1<<20)
        deadline=time.monotonic()+4
        while stats(p)[3]<limit-65536 and time.monotonic()<deadline:time.sleep(.01)
        idle=stats(p)[3]
        time.sleep(.1)
        assert limit-65536<=idle<=limit and stats(p)[3]==idle
        with urllib.request.urlopen(urllib.request.Request(url,method="HEAD"),timeout=5) as r:
            assert int(r.headers["Content-Length"])==Prefetch.size
        assert stats(p)[3]==idle and not cache.exists()
        start=Prefetch.size-145
        req=urllib.request.Request(url,headers={"Range":f"bytes={start}-"})
        with urllib.request.urlopen(req,timeout=5) as r:
            assert r.status==206 and r.read()==bytes(v%256 for v in range(start,Prefetch.size))
        assert Prefetch.calls==1
        print("PASS idle cache allocates and fetches nothing until a reader; 96 MiB bounded prefetch and tail follow one upstream GET")
    finally:p.terminate();p.wait();server.shutdown()

    # A verified range must complete before the source supplies its
    # intervening prefix. Returning a changed entity does not leak a byte.
    gate=threading.Event()
    held_range=threading.Event()
    class RandomSeek(http.server.BaseHTTPRequestHandler):
        requests=[]
        payload=Prefetch.block
        size=64*(1<<20)
        changed=False
        stalled_at=None
        def log_message(self,*_):pass
        def do_GET(self):
            raw=self.headers.get("Range")
            type(self).requests.append((raw,self.headers.get("If-Range")))
            if raw is None:
                self.send_response(200);self.send_header("Content-Length",str(self.size))
                self.send_header("ETag",'"RandomExact"');self.end_headers()
                try:
                    self.wfile.write(self.payload)
                    gate.wait(8)
                except (BrokenPipeError,ConnectionResetError):pass
                return
            begin,end=map(int,raw.removeprefix("bytes=").split("-"))
            self.send_response(206);self.send_header("Content-Length",str(end-begin+1))
            self.send_header("Content-Range",f"bytes {begin}-{end}/{self.size}")
            self.send_header("ETag",'"Changed"' if self.changed else '"RandomExact"')
            self.end_headers()
            if begin==self.stalled_at:
                held_range.set()
                gate.wait(8)
            try:
                # Exact patterned data, in bounded blocks: prefetch may now
                # extend the validated range beyond the client's tiny read.
                block=bytes(range(256))*256
                while begin<=end:
                    n=min(len(block),end-begin+1);shift=begin%256
                    self.wfile.write((block[shift:]+block[:shift])[:n]);begin+=n
            except (BrokenPipeError,ConnectionResetError):pass
    server=http.server.ThreadingHTTPServer(("127.0.0.1",0),RandomSeek)
    threading.Thread(target=server.serve_forever,daemon=True).start()
    cache=tmp/"random-cache"
    p=subprocess.Popen([str(binary),f"http://127.0.0.1:{server.server_port}/media",str(cache)],stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True,env=os.environ|{"MYVID_COMPRESSED_CACHE_MIB":"16"})
    try:
        url=p.stdout.readline().strip()
        start,end=(48*(1<<20))+37,(48*(1<<20))+292
        req=urllib.request.Request(url,headers={"Range":f"bytes={start}-{end}"})
        with urllib.request.urlopen(req,timeout=3) as r:
            assert r.status==206 and r.read()==bytes(i%256 for i in range(start,end+1))
        prefetch_end=end+12*(1<<20)
        assert RandomSeek.requests==[(None,None),(f"bytes={start}-{prefetch_end}",'"RandomExact"')]
        deadline=time.monotonic()+4
        while stats(p)[3]<12*(1<<20) and time.monotonic()<deadline:time.sleep(.01)
        assert 12*(1<<20)<=stats(p)[3]<=16*(1<<20) and not cache.exists()
        print("PASS far precise range seek skips 48 MiB of undelivered prefix and prefetches within RAM budget")
        RandomSeek.changed=True
        with urllib.request.urlopen(req,timeout=3) as r:
            assert r.read()==bytes(i%256 for i in range(start,end+1))
        assert len(RandomSeek.requests)==2
        print("PASS validated far-range rewind is served entirely from RAM even when the origin changes")
        # Test a genuinely cold byte outside the prefetched window.
        start+=14*(1<<20)
        end+=14*(1<<20)
        req=urllib.request.Request(url,headers={"Range":f"bytes={start}-{end}"})
        try:
            urllib.request.urlopen(req,timeout=3).read()
        except urllib.error.HTTPError as error:
            assert error.code==502 and not error.read()
        else:raise AssertionError("random seek relayed changed representation")
        print("PASS far range seek rejects changed representation before downstream headers")
        RandomSeek.changed=False
        RandomSeek.stalled_at=start
        old=urllib.request.urlopen(req,timeout=4)
        try:
            assert held_range.wait(2)
            rewind=urllib.request.Request(url,headers={"Range":"bytes=0-63"})
            with urllib.request.urlopen(rewind,timeout=3) as response:
                assert response.status==206 and response.read()==RandomSeek.payload[:64]
            import http.client
            try:old.read()
            except http.client.IncompleteRead as error:assert not error.partial
            else:raise AssertionError("superseded seek stayed mounted")
            print("PASS rewind replaces a stalled far seek without waiting on the old origin request")
        finally:old.close()

        # The preceding origin is still idle. Relay replacement must not wait
        # for it or populate the skipped prefix to serve the new position.
        held_range.clear()
        old=urllib.request.urlopen(req,timeout=4)
        try:
            assert held_range.wait(2)
            new_start=start+(1<<20)
            new_end=new_start+255
            newest=urllib.request.Request(url,headers={"Range":f"bytes={new_start}-{new_end}"})
            begin=time.monotonic()
            with urllib.request.urlopen(newest,timeout=2) as response:
                assert response.status==206
                assert response.read()==bytes(i%256 for i in range(new_start,new_end+1))
            elapsed=time.monotonic()-begin
            try:old.read()
            except http.client.IncompleteRead as error:assert not error.partial
            else:raise AssertionError("superseded far relay was retained")
            assert len([r for r,_ in RandomSeek.requests if r is None])==1
            assert not cache.exists() and stats(p)[3]<=16*(1<<20)
            print(f"PASS far-to-far replacement retires idle relay and returns new exact bytes in {elapsed*1000:.0f} ms")
        finally:old.close()


    finally:gate.set();p.terminate();p.wait();server.shutdown()

with tempfile.TemporaryDirectory(dir=ROOT/".tmp") as d:
    import select
    tmp=Path(d)
    harness=tmp/"stream-zip.rs"
    harness.write_text(f'''#[path="{ROOT}/src/transport.rs"] mod transport;
fn main() {{
 let args:Vec<_>=std::env::args().collect();
 let cancel=std::sync::atomic::AtomicBool::new(false);
 let announce=|name:&str,path:&std::path::Path|{{
    println!("{{name}}\t{{}}",path.display());
    if args.get(4).is_some_and(|value|value=="cancel") {{
        cancel.store(true,std::sync::atomic::Ordering::Release);
    }}
    Ok(())
 }};
 let dir=std::path::Path::new(&args[2]);
 let limit=args[3].parse().unwrap();
 let opened=if args[1].starts_with("http") {{
    transport::extract_remote_streaming(&args[1],dir,&cancel,limit,announce)
 }} else {{
    transport::extract_local_streaming(std::path::Path::new(&args[1]),dir,0,&cancel,limit,announce)
 }};
 match opened {{
  Ok(result)=>println!("done {{}}",result.len()),
  Err(error)=>{{eprintln!("{{error}}");std::process::exit(2);}}
 }}
}}''')
    binary=tmp/"stream-zip"
    subprocess.run(["rustc","--edition=2021","-Awarnings",str(harness),"-o",str(binary)],check=True)
    first=b"first"*13107
    second=b"second"*21977
    with zipfile.ZipFile(tmp/"parts.zip","w") as z:
        z.writestr("first.mkv",first)
        z.writestr("second.mkv",second)
    data=(tmp/"parts.zip").read_bytes()
    gate=threading.Event()
    pristine=data
    class StreamZip(http.server.BaseHTTPRequestHandler):
        calls=0
        unknown=False
        protocol_version="HTTP/1.1"
        def log_message(self,*_):pass
        def do_GET(self):
            type(self).calls+=1
            self.send_response(200)
            if self.unknown:self.send_header("Transfer-Encoding","chunked")
            else:self.send_header("Content-Length",str(len(data)))
            self.end_headers()
            cutoff=len(first)+1024
            def send(block):
                if self.unknown:self.wfile.write(f"{len(block):x}\r\n".encode()+block+b"\r\n")
                else:self.wfile.write(block)
                self.wfile.flush()
            try:
                send(data[:cutoff])
                if gate.wait(5):
                    send(data[cutoff:])
                    if self.unknown:self.wfile.write(b"0\r\n\r\n")
            except (BrokenPipeError,ConnectionResetError):pass
    class ZipServer(http.server.ThreadingHTTPServer):
        def handle_error(self, request, client_address):
            import sys
            if not isinstance(sys.exception(), (ConnectionResetError,BrokenPipeError)):
                super().handle_error(request, client_address)
    server=ZipServer(("127.0.0.1",0),StreamZip)
    threading.Thread(target=server.serve_forever,daemon=True).start()
    origin=f"http://127.0.0.1:{server.server_port}/remote.zip"
    p=subprocess.Popen([str(binary),origin,str(tmp/"out"),str(1<<20)],stdout=subprocess.PIPE,text=True)
    try:
        assert select.select([p.stdout],[],[],4)[0],"first ZIP entry waited for archive EOF"
        name,path=p.stdout.readline().strip().split("\t")
        assert name=="first.mkv" and Path(path).read_bytes()==first
        gate.set()
        rest=p.communicate(timeout=5)[0].splitlines()
        name,path=rest[0].split("\t")
        assert name=="second.mkv" and Path(path).read_bytes()==second
        assert rest[1:]==["done 2"] and p.returncode==0 and StreamZip.calls==1
        print("PASS native remote ZIP publishes a completed file before origin EOF using one GET")
        limited=subprocess.run([str(binary),origin,str(tmp/"limited"),"1024"],capture_output=True,text=True,timeout=5)
        assert limited.returncode==2 and not limited.stdout and not list((tmp/"limited").iterdir())
        print("PASS native remote ZIP disk budget rejects and removes incomplete entry")
        damaged=bytearray(pristine)
        damaged[damaged.index(first)+10] ^= 1
        data=bytes(damaged)
        bad=subprocess.run([str(binary),origin,str(tmp/"corrupt"),str(1<<20)],capture_output=True,text=True,timeout=5)
        assert bad.returncode==2 and not bad.stdout and not list((tmp/"corrupt").iterdir())
        print("PASS native remote ZIP corrupt CRC is rejected before entry publication")

        later_corrupt=bytearray(pristine)
        later_corrupt[later_corrupt.index(second)+10] ^= 1
        local=tmp/"local-later-corrupt.zip"
        local.write_bytes(later_corrupt)
        partial=subprocess.run([str(binary),str(local),str(tmp/"local-partial"),str(1<<20)],
                               capture_output=True,text=True,timeout=5)
        assert partial.returncode==2 and len(partial.stdout.splitlines())==1
        first_name,first_path=partial.stdout.strip().split("\t")
        assert first_name=="first.mkv" and Path(first_path).read_bytes()==first
        assert len(list((tmp/"local-partial").iterdir()))==1
        print("PASS local ZIP publishes first verified entry without waiting for a corrupt later entry")

        data=pristine
        StreamZip.unknown=True
        gate.clear()
        unknown=subprocess.Popen([str(binary),origin,str(tmp/"unknown"),str(1<<20)],
                                 stdout=subprocess.PIPE,text=True)
        try:
            assert select.select([unknown.stdout],[],[],4)[0],"unknown ZIP waited for EOF"
            name,path=unknown.stdout.readline().strip().split("\t")
            assert name=="first.mkv" and Path(path).read_bytes()==first
            gate.set()
            rest=unknown.communicate(timeout=5)[0].splitlines()
            assert unknown.returncode==0 and rest[-1]=="done 2"
        finally:
            gate.set()
            if unknown.poll() is None:unknown.terminate();unknown.wait()
        print("PASS unknown-length chunked ZIP publishes verified entry before upstream EOF")

        local_cancel=subprocess.run([str(binary),str(tmp/"parts.zip"),str(tmp/"local-cancel"),
                                     str(1<<20),"cancel"],capture_output=True,text=True,timeout=5)
        assert local_cancel.returncode==2 and len(local_cancel.stdout.splitlines())==1
        assert len(list((tmp/"local-cancel").iterdir()))==1
        print("PASS archive cancellation publishes no later entries and preserves the verified first entry")

        malicious=tmp/"traversal.zip"
        with zipfile.ZipFile(malicious,"w") as z:
            z.writestr("../escape.mkv",first)
        sandbox=tmp/"sandbox"
        traversal=subprocess.run([str(binary),str(malicious),str(sandbox),str(1<<20)],
                                 capture_output=True,text=True,timeout=5)
        assert traversal.returncode==0 and not (tmp/"escape.mkv").exists()
        assert (sandbox/"1.mkv").read_bytes()==first
        print("PASS archive traversal-like names never become output paths")

        too_many=tmp/"too-many.zip"
        with zipfile.ZipFile(too_many,"w") as z:
            for i in range(8193):z.writestr(f"{i}.ignored",b"")
        many=subprocess.run([str(binary),str(too_many),str(tmp/"too-many"),str(1<<20)],
                            capture_output=True,text=True,timeout=5)
        assert many.returncode==2 and "entry count exceeds limit" in many.stderr
        print("PASS archive metadata count includes skipped entries")


    finally:
        gate.set()
        if p.poll() is None:p.terminate();p.wait()
        server.shutdown()
