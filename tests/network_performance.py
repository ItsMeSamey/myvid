#!/usr/bin/env python3
"""Full-speed production CUDA HLS/fMP4 playback with a bounded private origin."""
import argparse
import http.server
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import threading
import time

from performance import ROOT, SCRATCH, isolated_environment, installed_player_active, terminate

def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary",type=Path,required=True)
    parser.add_argument("--fixture",type=Path,required=True,help="Synthetic local 1080p60/8s H264 fixture under .tmp")
    args=parser.parse_args()
    source=args.fixture.resolve(strict=True)
    if not source.is_relative_to(SCRATCH.resolve()):parser.error("use a synthetic fixture under .tmp")
    binary=args.binary.resolve(strict=True)
    env=isolated_environment()
    if installed_player_active():raise RuntimeError("Installed MyVid is active")
    with tempfile.TemporaryDirectory(prefix="network-perf-",dir=SCRATCH) as raw:
        folder=Path(raw)
        subprocess.run(["ffmpeg","-hide_banner","-loglevel","error","-nostdin","-i",str(source),"-c","copy","-f","hls","-hls_time","4","-hls_playlist_type","vod","-hls_segment_type","fmp4","-hls_segment_filename",str(folder/"clip-%03d.m4s"),str(folder/"movie.m3u8")],check=True)
        files={p.name:p for p in folder.iterdir() if p.is_file()};requests=[];lock=threading.Lock()
        class Origin(http.server.BaseHTTPRequestHandler):
            def log_message(self,*_):pass
            def do_HEAD(self):self.serve(False)
            def do_GET(self):self.serve(True)
            def serve(self,body):
                name=self.path.split("?")[0].removeprefix("/")
                path=files.get(name)
                if not path:self.send_error(404);return
                size=path.stat().st_size;start=0;end=size-1;status=200
                if self.headers.get("Range"):
                    match=re.fullmatch(r"bytes=(\d+)-(\d*)",self.headers["Range"])
                    if not match:self.send_error(416);return
                    start=int(match[1]);end=min(end,int(match[2])) if match[2] else end
                    if start>end:self.send_error(416);return
                    status=206
                time.sleep(.015)
                self.send_response(status);self.send_header("Content-Length",str(end-start+1))
                self.send_header("Content-Type","application/vnd.apple.mpegurl" if name.endswith(".m3u8") else "video/mp4")
                self.send_header("Accept-Ranges","bytes")
                if status==206:self.send_header("Content-Range",f"bytes {start}-{end}/{size}")
                self.end_headers()
                with lock:requests.append((self.command,name,status))
                if body:
                    try:
                        with path.open("rb") as stream:
                            stream.seek(start);remaining=end-start+1
                            while remaining:
                                block=stream.read(min(65536,remaining))
                                if not block:break
                                self.wfile.write(block);remaining-=len(block)
                    except (BrokenPipeError,ConnectionResetError):pass
        server=http.server.ThreadingHTTPServer(("127.0.0.1",0),Origin)
        server.daemon_threads=True
        worker=threading.Thread(target=server.serve_forever,daemon=True);worker.start()
        log=folder/"player.log"
        process=None
        try:
            with log.open("wb") as out:
                process=subprocess.Popen([str(binary),"--self-test",f"http://127.0.0.1:{server.server_port}/movie.m3u8"],env={**env,"MYVID_PERF_TEST":"1","MYVID_HWDEC":"cuda","MYVID_QUIET_TEST":"1","MYVID_TEST_NO_PREFS":"1"},stdout=out,stderr=subprocess.STDOUT)
                deadline=time.monotonic()+35
                while process.poll() is None:
                    if installed_player_active():raise RuntimeError("Installed player opened during benchmark")
                    if time.monotonic()>deadline:raise RuntimeError("HLS playback did not reach EOF")
                    time.sleep(.1)
            text=log.read_text(errors="replace")
            result=next(json.loads(line.removeprefix("MYVID_PERF_JSON ")) for line in text.splitlines() if line.startswith("MYVID_PERF_JSON "))
            print(json.dumps({"metrics":result,"requests":requests},indent=2))
            assert process.returncode==0 and result["eof"] and result["backend"]=="cuda",text
            assert result["gpu_decoded"]>=475 and result["zero_copy_presented"]>=475,result
            assert result["dropped"]<=5 and result["audio"]>=365000,result
            assert requests[0][:2]==("GET","movie.m3u8") and not any(r[0]=="HEAD" for r in requests),requests
        finally:
            terminate(process);server.shutdown();worker.join()
if __name__=="__main__":main()
