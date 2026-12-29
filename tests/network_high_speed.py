#!/usr/bin/env python3
"""Exercise accelerated finite HEVC VOD against a bursty progressive origin.

Run in tests/sandbox.sh wayland to isolate video and muted audio. The origin
serves exact ranges and strong validators; deliberate delays are reproducible.
"""
import argparse, http.server, json, os, pathlib, re, subprocess, tempfile, threading, time
ROOT = pathlib.Path(__file__).resolve().parents[1]
def main():
    ap=argparse.ArgumentParser();ap.add_argument('--binary',type=pathlib.Path,default=ROOT/'build/qa/myvid');ap.add_argument('--rate',type=float,default=2.2);ap.add_argument('--slow',action='store_true');ap.add_argument('--backend',choices=['software','cuda'],default='software');ap.add_argument('--source',type=pathlib.Path);ap.add_argument('--assert-min',type=float,default=0.85);a=ap.parse_args()
    if os.getenv('MYVID_ISOLATED_TEST')!='1' or os.getenv('PULSE_SINK')!='myvid_null':raise SystemExit('Run inside private Wayland test sandbox')
    if a.backend=='cuda':
        for p in pathlib.Path('/proc').glob('[0-9]*/exe'):
            try:
                if p.readlink()==pathlib.Path('/usr/bin/myvid'):raise SystemExit('User MyVid is running; defer GPU test')
            except OSError:pass
    with tempfile.TemporaryDirectory(prefix='high-speed-',dir=ROOT/'.tmp') as temp:
        d=pathlib.Path(temp);src=a.source or d/'fixture.mkv'
        if not a.source:
            subprocess.run(['nice','-n','15','ffmpeg','-v','error','-f','lavfi','-i','testsrc2=s=960x540:r=24','-f','lavfi','-i','sine=f=440:sample_rate=48000','-t','14','-pix_fmt','yuv420p10le','-c:v','libx265','-preset','ultrafast','-b:v','5M','-x265-params','pools=2:frame-threads=2:log-level=error','-c:a','aac','-y',str(src)],check=True)
        size=src.stat().st_size;log=[];lock=threading.Lock()
        class Origin(http.server.BaseHTTPRequestHandler):
            protocol_version='HTTP/1.1'
            def log_message(self,*_):pass
            def do_HEAD(self):self.run(False)
            def do_GET(self):self.run(True)
            def run(self,body):
                start=0;end=size-1;status=200
                if self.headers.get('Range'):
                    m=re.fullmatch(r'bytes=(\d+)-(\d*)',self.headers['Range'])
                    if not m:self.send_error(416);return
                    start=int(m[1]);end=min(end,int(m[2])) if m[2] else end;status=206
                    if start>end:self.send_error(416);return
                self.send_response(status);self.send_header('Content-Length',str(end-start+1));self.send_header('Content-Type','video/x-matroska');self.send_header('Accept-Ranges','bytes');self.send_header('ETag','"myvid-highspeed-test"')
                if status==206:self.send_header('Content-Range',f'bytes {start}-{end}/{size}')
                self.end_headers();
                with lock: log.append((self.command,start,end))
                if not body:return
                try:
                    with src.open('rb') as f:
                        f.seek(start);remaining=end-start+1;written=0
                        while remaining:
                            block=f.read(min(65536,remaining));self.wfile.write(block);remaining-=len(block);written+=len(block)
                            if a.slow and written>512*1024:
                                time.sleep(.018)
                                if written%(256*1024)==0:time.sleep(.20)
                except (BrokenPipeError,ConnectionResetError):pass
        server=http.server.ThreadingHTTPServer(('127.0.0.1',0),Origin);server.daemon_threads=True;t=threading.Thread(target=server.serve_forever,daemon=True);t.start()
        try:
            env={**os.environ,'MYVID_PERF_TEST':'1','MYVID_TEST_SPEED':str(a.rate),'MYVID_HWDEC':a.backend,'MYVID_TEST_NO_PREFS':'1','MYVID_QUIET_TEST':'1'}
            result=subprocess.run([str(a.binary.resolve()),'--self-test',f'http://127.0.0.1:{server.server_port}/fixture.mkv'],env=env,capture_output=True,text=True,timeout=55)
            print(result.stderr[-3000:]);metrics=next((json.loads(l.removeprefix('MYVID_PERF_JSON ')) for l in result.stderr.splitlines() if l.startswith('MYVID_PERF_JSON ')),None)
            if not metrics or result.returncode:raise RuntimeError('high-speed playback did not reach verified EOF')
            print(json.dumps({'metrics':metrics,'source_bytes':size,'origin_requests':log},indent=2));assert metrics['speed']==a.rate and metrics['eof'];assert metrics['presented']>=metrics['decoded']*a.assert_min,metrics
            assert metrics.get('actual_swaps',0)>=metrics['presented']*0.95,metrics
            assert metrics['audio']>0,metrics
        finally:server.shutdown();t.join();server.server_close()
if __name__=='__main__':main()
