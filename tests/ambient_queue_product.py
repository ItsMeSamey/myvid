#!/usr/bin/env python3
"""Ordinary product queue/glow via private MyWM public capture + MPRIS.

No user media, host display, GPU device, temperatures or release QA hooks.
Optional separately pinned QA binary verifies numeric attachment budget.
"""
import hashlib,http.server,json,os,re,stat,statistics,subprocess as S,threading,time
from pathlib import Path as P
from private_headless import PrivateHeadlessSession,require_isolation,wait_for

root=P('/work/run')
player=P('/inputs/myvid')
wm=P('/inputs/mywm')
weston=P('/weston')
mode=os.environ['MYVID_QUEUE_PRODUCT_MODE']
assert mode in ('product','qa-memory')
fault=os.environ['MYVID_QUEUE_INITIAL_5XX'];assert fault in ('0','1')
initial_5xx=fault=='1'
parent_mnt=os.environ['MYWM_TEST_PARENT_MNT_NS']
parent_pid=os.environ['MYWM_TEST_PARENT_PID_NS']
require_isolation(root,parent_mnt,parent_pid)
pins=json.loads((root/'pins.json').read_text())
def digest(p):
    with p.open('rb') as f:return hashlib.file_digest(f,'sha256').hexdigest()
for name,p in (('player',player),('mywm',wm),('helper',P('/inputs/private_headless.py')),('weston',weston/'bin/weston')):
    assert digest(p)==pins[name]
W,H=960,540
root_media=root/'media';root_media.mkdir(mode=0o700)
fixtures=[]
# Exact black encoded bars on the first raster (90 output pixels).
# Second has actual external 135px margins, not baked black pixels.
for name,color,height,flt in [('encoded-red','red',120,'pad=320:180:0:30:black'),
                             ('external-blue','blue',90,'null')]:
    p=root_media/(name+'.mkv')
    S.run(['/usr/bin/ffmpeg','-nostdin','-hide_banner','-loglevel','error','-n',
           '-filter_threads','1','-f','lavfi','-i',f'color=c={color}:s=320x{height}:r=24',
           '-vf',flt,'-t','24','-an','-sn','-dn','-c:v','ffv1','-pix_fmt','yuv420p','-threads','1',str(p)],
          check=True,timeout=30)
    streams=json.loads(S.check_output(['/usr/bin/ffprobe','-v','error','-show_entries',
        'stream=codec_name,codec_type,width,height','-of','json',str(p)],timeout=5))['streams']
    assert streams==[dict(codec_name='ffv1',codec_type='video',width=320,height=180 if name.startswith('encoded') else 90)],streams
    assert p.stat().st_size<4*1024*1024
    fixtures.append(dict(name=name,path=p,sha256=digest(p),bytes=p.stat().st_size,streams=streams))
receipts={'mode':mode,'initial_5xx':initial_5xx,'artifact_pins':pins,'private_software_output':[W,H],
          'fixtures':[{k:v for k,v in f.items() if k!='path'} for f in fixtures],'phases':[],
          'measurement_scope':'owned PID RAM only; no GPU exposed; QA mode nominal admitted attachments, not physical VRAM'}
s=PrivateHeadlessSession(root,weston,wm,parent_mnt=parent_mnt,parent_pid=parent_pid,
                         executables=(player,),size=(W,H),focus_config=False)

# The real CLI only forwards remote arguments to an existing queue.
# Serve exactly the second *owned synthetic* file on namespace-local lo,
# never a user path or external host. This is the genuine ordinary route.
wire=fixtures[1]['path'].read_bytes()
requests=[]
responses=[]
class Origin(http.server.BaseHTTPRequestHandler):
    def log_message(self,*_):pass
    def respond(self,head):
        if self.path!='/external-blue.mkv':
            self.send_error(404);return
        rng=self.headers.get('Range')
        requests.append((self.command,rng))
        if initial_5xx and requests==[('GET',None)]:
            # Complete transient status before any media admission. The
            # actual player must not treat the error body as media or
            # honor the hostile unbounded Retry-After delay.
            responses.append(503)
            self.send_response(503)
            self.send_header('Content-Length','4')
            self.send_header('Retry-After','600')
            self.send_header('Connection','close')
            self.end_headers()
            try:self.wfile.write(b'FAIL')
            except (BrokenPipeError,ConnectionResetError):pass
            return
        start,end=0,len(wire)-1
        if rng:
            m=re.fullmatch(r'bytes=(\d+)-(\d*)',rng)
            if not m:self.send_error(416);return
            start=int(m[1]);end=min(end,int(m[2])) if m[2] else end
            if start>end:self.send_error(416);return
        responses.append(206 if rng else 200)
        self.send_response(206 if rng else 200)
        self.send_header('Content-Type','video/x-matroska')
        self.send_header('Accept-Ranges','bytes')
        self.send_header('ETag','"owned-ambient-blue"')
        self.send_header('Content-Length',str(end-start+1))
        if rng:self.send_header('Content-Range',f'bytes {start}-{end}/{len(wire)}')
        self.end_headers()
        if not head:
            try:self.wfile.write(wire[start:end+1])
            except (BrokenPipeError,ConnectionResetError):pass
    def do_GET(self):self.respond(False)
    def do_HEAD(self):self.respond(True)
origin=http.server.ThreadingHTTPServer(('127.0.0.1',0),Origin)
origin_thread=threading.Thread(target=origin.serve_forever,daemon=True)
remote=f'http://127.0.0.1:{origin.server_port}/external-blue.mkv'
def progress():
    (root/'ambient-product-progress.json').write_text(json.dumps(receipts,indent=2)+'\n')

def owned_memory(p):
    assert p.poll() is None and P(f'/proc/{p.pid}/exe').samefile(player)
    keys=('VmRSS','VmHWM','VmSwap','Pss','Pss_Anon','Pss_File','Private_Clean','Private_Dirty','Swap')
    result={}
    for fname in ('status','smaps_rollup'):
        for key,value in re.findall(r'^(\w+):\s+(\d+) kB$',P(f'/proc/{p.pid}/{fname}').read_text(),re.M):
            if key in keys: result[key+'_bytes']=int(value)*1024
    assert result['VmRSS_bytes']>0 and result['Pss_bytes']>0
    return result

def capture():
    cap=s.ipc('screenshot')['capture_id']
    png=P(wait_for(lambda:s.ipc('screenshot_result',capture_id=cap).get('path'),'private screenshot'))
    assert png.resolve()==png and png.is_relative_to(root/'home') and png.suffix=='.png'
    st=png.lstat()
    assert stat.S_ISREG(st.st_mode) and st.st_uid==os.getuid() and 0<st.st_size<4*1024*1024
    try:
        pixels=S.check_output(['/usr/bin/ffmpeg','-nostdin','-v','error','-i',str(png),'-frames:v','1',
                               '-f','rawvideo','-pix_fmt','rgb24','-'],timeout=6)
        assert len(pixels)==W*H*3
        return pixels,digest(png)
    finally:
        now=png.lstat()
        assert (now.st_dev,now.st_ino,now.st_size,now.st_mtime_ns)==(st.st_dev,st.st_ino,st.st_size,st.st_mtime_ns)
        png.unlink() # only exact owned synthetic capture; retain numeric proof/hash

def patch(pixels,y):
    return [round(statistics.mean(pixels[(row*W+x)*3+c]
              for row in range(y-1,y+2) for x in range(W//2-40,W//2+40)),3) for c in range(3)]

def glow_probe(pixels,channel,margin,on):
    # Screen-space patch averages cancel per-code stationary dither. Top
    # margin is clear of the ordinary bottom transport controls.
    ys=[max(2,int(margin*t)) for t in (.06,.25,.50,.75,.92)]
    rows=[patch(pixels,y) for y in ys]
    active=patch(pixels,H//2)
    color=lambda v:v[channel]
    dominant=lambda v:color(v)>max(v[i] for i in range(3) if i!=channel)+8
    assert color(active)>110 and dominant(active),active
    levels=[color(x) for x in rows]
    if on:
        ok=all(dominant(x) for x in rows) and levels[0]>4 and levels[-1]>levels[0]+15 and all(a<=b+2.5 for a,b in zip(levels,levels[1:]))
    else:ok=all(max(x)<=4 for x in rows)
    return ok,dict(rows=ys,rgb_patch_means=rows,active=active,channel=channel,margin_px=margin)

path='/org/mpris/MediaPlayer2'
iface='org.mpris.MediaPlayer2.Player'
settings=root/'config/myvid/myvid.conf'
def arm(on,first,tag,queue=False):
    settings.parent.mkdir(mode=0o700,exist_ok=True)
    assert not settings.is_symlink() and (not settings.exists() or settings.is_file())
    settings.write_text('[General]\nambient='+('true' if on else 'false')+'\n')
    old=s.windows();assert not old
    ev={'MYVID_HWDEC':'software','CUDA_VISIBLE_DEVICES':'-1','QT_SCALE_FACTOR':'1',
        '__EGL_VENDOR_LIBRARY_FILENAMES':'/usr/share/glvnd/egl_vendor.d/50_mesa.json',
        'PULSE_SERVER':'unix:/run/no-pulse','WAYLAND_DEBUG':'client'}
    p=s.launch_client([player,first],tag,ev)
    service=f'org.mpris.MediaPlayer2.myvid.instance{p.pid}'
    def call(method,*args,check=True,tool='call'):
        assert p.poll() is None
        cmd=['/usr/bin/gdbus',tool,'--session','--dest',service,'--object-path',path]
        if tool=='call':cmd+=['--method',method,*map(str,args)]
        return S.run(cmd,env=s.client_env(),check=check,text=True,capture_output=True,timeout=5)
    def prop(k):
        return call('org.freedesktop.DBus.Properties.Get',iface,k).stdout
    def track():
        m=re.search(r"objectpath '([^']+)'",prop('Metadata'));return m.group(1) if m else None
    def pos():return int(re.search(r'int64 (-?\d+)',prop('Position')).group(1))
    def wait_mpris(predicate,why):
        def bounded():
            try:return predicate()
            except (S.CalledProcessError,ValueError,AttributeError):return None
        return wait_for(bounded,why,22)
    def mapped():
        windows=s.windows()
        assert len(windows)<=1,windows
        return next(iter(windows),None)
    ident=wait_for(mapped,'ordinary player mapped',20)
    s.ipc('fullscreen',id=ident,enabled=True)
    wait_for(lambda:s.windows().get(ident,{}).get('rect')==[0,0,W,H],'ordinary fullscreen geometry',15)
    s.move(2,2)
    initial=wait_mpris(lambda:track() if "'Playing'" in prop('PlaybackStatus') and pos()>1_600_000 else None,'first rendered timeline')
    introspection=call('',tool='introspect').stdout
    assert ('org.myvid.Diagnostics' in introspection)==(mode=='qa-memory')
    def phase(label,channel,margin,identity):
        # Allow the encoded detector its independent earned frame votes;
        # no app self-test or forced repaint.
        wait_mpris(lambda:track()==identity and "'Playing'" in prop('PlaybackStatus') and pos()>2_000_000,'current timeline advances')
        last=None
        for _ in range(3):
            raw,sha=capture();good,last=glow_probe(raw,channel,margin,on)
            if good:break
            time.sleep(.7)
        else:raise AssertionError((label,last))
        assert set(s.windows())=={ident} and track()==identity
        data=dict(label=label,ambient=on,track=identity,capture_sha256=sha,visual=last,samples=[])
        for _ in range(5):
            data['samples'].append(owned_memory(p))
            time.sleep(.20)
        data['median_pss_bytes']=statistics.median(v['Pss_bytes'] for v in data['samples'])
        if mode=='qa-memory':
            raw=call('org.myvid.Diagnostics.GetVideoMemoryStats').stdout
            def number(k):
                m=re.search(r"'"+re.escape(k)+r"': <(?:uint64 )?(\d+)>",raw)
                assert m,k
                return int(m.group(1))
            metrics={k:number(k) for k in ('total_effect_nominal_bytes','embedded_detection_nominal_bytes',
              'compact_effect_nominal_bytes','history_nominal_bytes','prefilter_nominal_bytes','video_plane_nominal_bytes')}
            assert 0<metrics['video_plane_nominal_bytes']<=320*180*4
            assert metrics['total_effect_nominal_bytes']<=72000
            assert metrics['embedded_detection_nominal_bytes']==(2624 if on else 0),metrics
            data['qa_nominal_attachment_bytes']=metrics
        receipts['phases'].append(data);progress()
    phase(tag+'-first',0 if queue else 2,90 if queue else 135,initial)
    if queue:
        enqueued=s.launch_client([player,remote],tag+'-enqueue',ev)
        assert enqueued.wait(timeout=10)==0
        wait_mpris(lambda:'true' in prop('CanGoNext'),'ordinary CLI enqueue')
        assert not requests,'queue must not preopen the unselected source'
        call(iface+'.Next')
        second=wait_mpris(lambda:track() if track() and track()!=initial and pos()>800_000 and any(method=='GET' for method,_ in requests) else None,'ordinary Next selected')
        phase(tag+'-next',2,135,second)
        call(iface+'.Previous')
        returned=wait_mpris(lambda:track() if track() and track()!=second and pos()>800_000 else None,'ordinary Previous selected')
        phase(tag+'-previous',0,90,returned)
    call('org.mpris.MediaPlayer2.Quit')
    assert p.wait(timeout=10)==0
    wait_for(lambda:not s.windows(),'private player retired')
    assert not P(f'/proc/{p.pid}/exe').exists()
    if mode=='product':
        assert 'org.myvid.Diagnostics' not in introspection
    assert '.commit(' in (root/(tag+'.log')).read_text(errors='replace')
origin_thread.start()
try:
    with s:
        assert not s.stat_socket.exists(),'require ordinary MyWM release'
        arm(True,fixtures[0]['path'],'on',queue=True)
        arm(False,fixtures[1]['path'],'off')
finally:
    origin.shutdown();origin.server_close();origin_thread.join(timeout=3)
assert requests==[('GET',None)]*(2 if initial_5xx else 1),requests
assert responses==([503,200] if initial_5xx else [200]),responses
receipts['origin_requests']=requests
receipts['origin_statuses']=responses
receipts['pass']=True
(root/'ambient-product-result.json').write_text(json.dumps(receipts,indent=2)+'\n')
print('MYVID_PRIVATE_AMBIENT_QUEUE_PASS',mode)
