#!/usr/bin/env python3
"""Private software-GL native mixed-edge lifecycle regression; only generated silent media."""
import hashlib, json, os, pathlib as P, re, socket, subprocess as S, time
assert P.Path.cwd()==P.Path('/fixture') and os.getenv('MYVID_PRIVATE_HIDDEN_QUEUE')=='1'
assert not any(os.path.lexists(p) for p in ('/home/a','/run/user','/dev/dri','/dev/nvidia0','/dev/nvidiactl','/dev/snd','/dev/input','/dev/bus/usb'))
assert S.check_output(['/usr/bin/stat','-f','-c','%T','/fixture'],text=True).strip()=='tmpfs'
root=P.Path('/fixture/work');root.mkdir(mode=0o700)
media=root/'media';media.mkdir(mode=0o700)
runtime=root/'runtime';runtime.mkdir(mode=0o700)
children=[];logs=[]
def receipt(name,value):
    with (root/name).open('x') as f:json.dump(value,f,sort_keys=True);f.write('\n')
def env_for(tag):
    d=root/tag;d.mkdir(mode=0o700)
    for v in ('home','config','cache','state','data','tmp'):(d/v).mkdir(mode=0o700)
    env=dict(os.environ,HOME=str(d/'home'),XDG_RUNTIME_DIR=str(runtime),XDG_CONFIG_HOME=str(d/'config'),
        XDG_CACHE_HOME=str(d/'cache'),XDG_STATE_HOME=str(d/'state'),XDG_DATA_HOME=str(d/'data'),
        TMPDIR=str(d/'tmp'),DBUS_SESSION_BUS_ADDRESS=f'unix:path={runtime}/no-session',
        DBUS_SYSTEM_BUS_ADDRESS=f'unix:path={runtime}/no-system',
        PULSE_SERVER=f'unix:{runtime}/no-pulse',PULSE_SINK='myvid_null',LIBGL_ALWAYS_SOFTWARE='1',
        LP_NUM_THREADS='1',CUDA_VISIBLE_DEVICES='-1',__EGL_VENDOR_LIBRARY_FILENAMES='/usr/share/glvnd/egl_vendor.d/50_mesa.json')
    for k in ('DISPLAY','WAYLAND_DISPLAY','WAYLAND_SOCKET','QT_QPA_PLATFORM','QT_QPA_PLATFORMTHEME','QT_STYLE_OVERRIDE',
              'MYWM_LAUNCH_WORKSPACE','MYWM_DISABLE_VISIBILITY','WAYLAND_DEBUG','MYVID_TEST_PRESENT_QUEUE','MYVID_HEADLESS_TEST'):
        env.pop(k,None)
    return env
def launch(argv,env,tag,pipe=False):
    f=(root/f'{tag}.log').open('xb');logs.append(f)
    p=S.Popen([str(x) for x in argv],env=env,stdin=S.PIPE if pipe else S.DEVNULL,stdout=f,stderr=S.STDOUT)
    children.append(p);return p
def stop(p):
    if p.poll() is None:p.terminate()
    try:p.wait(timeout=3)
    except S.TimeoutExpired:p.kill();p.wait(timeout=3)
def logtext(tag):
    p=root/f'{tag}.log';assert p.is_file() and p.stat().st_size<=8*1024*1024
    return p.read_text(errors='replace')
def alive(*ps):assert all(p.poll() is None for p in ps),[(p.pid,p.returncode) for p in ps]
def wait(fn,desc,seconds=12):
    end=time.monotonic()+seconds
    while time.monotonic()<end:
        v=fn()
        if v:return v
        time.sleep(.035)
    raise AssertionError('timeout: '+desc)
def frames(width,height,bar,color,count):
    # Full-range RGB exact digital black, constant contrasting edges. A
    # center-only 12x12 marker varies in both position and value, so all
    # source frames are byte-distinct without changing border classification.
    base=b'\0'*(width*bar*3)+bytes(color)*(width*(height-2*bar))+b'\0'*(width*bar*3)
    assert len(base)==width*height*3
    seen=set()
    for n in range(count):
        f=bytearray(base);x=24+n%(width-48);y=height//2-6
        c=bytes((255,n&255,255-(n&255)))*12
        for j in range(12):
            off=((y+j)*width+x)*3;f[off:off+36]=c
        h=hashlib.sha256(f).digest();assert h not in seen;seen.add(h)
        yield f
def generate(name,width,height,bar,color):
    out=media/name;assert not out.exists()
    count=288
    p=launch(['/usr/bin/ffmpeg','-nostdin','-hide_banner','-loglevel','error','-n','-f','rawvideo','-pixel_format','rgb24',
              '-video_size',f'{width}x{height}','-framerate','24','-i','pipe:0','-map','0:v:0','-an','-sn','-dn',
              '-c:v','ffv1','-level','1','-threads','1','-g','1','-pix_fmt','bgr0','-color_range','pc','-f','matroska',out],
              env_for(name+'-gen'),name+'-ffmpeg',pipe=True)
    try:
        for f in frames(width,height,bar,color,count):p.stdin.write(f)
    finally:p.stdin.close()
    assert p.wait(timeout=20)==0,logtext(name+'-ffmpeg')
    assert out.is_file() and not out.is_symlink() and 0<out.stat().st_size<8*1024*1024
    # Read only generated fixture metadata; verify no audio/other streams
    # and lossless RGB dimensions. No remote URL or user media.
    result=S.run(['/usr/bin/ffprobe','-v','error','-show_entries','stream=codec_name,codec_type,width,height,pix_fmt','-of','json',str(out)],
                 check=True,capture_output=True,timeout=10,env=env_for(name+'-probe'))
    info=json.loads(result.stdout);assert info['streams']==[{'codec_name':'ffv1','codec_type':'video','width':width,'height':height,'pix_fmt':'bgr0'}],info
    receipt(name+'.json',{'frames':count,'distinct_raw_frames':count,'width':width,'height':height,'black_border_rows':bar,
                          'silent':True,'codec':'ffv1','sha256':hashlib.sha256(out.read_bytes()).hexdigest(),'bytes':out.stat().st_size})
    return out
def generate_nv12():
    # Limited-range digital black Y=16, neutral U/V=128; actual NV12
    # source bytes in NUT, not a codec-converted planar or RGB surrogate.
    width,height,bar,count=320,144,24,96
    out=media/'mixed-blue.nut';assert not out.exists()
    base_y=bytes((16,))*(width*bar)+bytes((75,))*(width*(height-2*bar))+bytes((16,))*(width*bar)
    base_uv=bytes((128,128))*(width//2*(bar//2))+bytes((210,80))*(width//2*((height-2*bar)//2))+bytes((128,128))*(width//2*(bar//2))
    assert len(base_y)+len(base_uv)==width*height*3//2
    p=launch(['/usr/bin/ffmpeg','-nostdin','-hide_banner','-loglevel','error','-n','-f','rawvideo','-pixel_format','nv12',
              '-video_size',f'{width}x{height}','-framerate','24','-i','pipe:0','-map','0:v:0','-an','-sn','-dn',
              '-c:v','rawvideo','-threads','1','-pix_fmt','nv12','-color_range','tv','-colorspace','bt709','-f','nut',out],
              env_for('nv12-gen'),'nv12-ffmpeg',pipe=True)
    seen=set()
    try:
        for n in range(count):
            data=bytearray(base_y+base_uv);x=24+n%(width-48);y=height//2-6
            for j in range(12):
                off=(y+j)*width+x;data[off:off+12]=bytes((120+n,))*12
            h=hashlib.sha256(data).digest();assert h not in seen;seen.add(h)
            p.stdin.write(data)
    finally:p.stdin.close()
    assert p.wait(timeout=20)==0,logtext('nv12-ffmpeg')
    assert out.is_file() and not out.is_symlink() and 0<out.stat().st_size<8*1024*1024
    result=S.run(['/usr/bin/ffprobe','-v','error','-show_entries','stream=codec_name,codec_type,width,height,pix_fmt,color_range','-of','json',str(out)],
                  check=True,capture_output=True,timeout=10,env=env_for('nv12-probe'))
    streams=json.loads(result.stdout)['streams'];assert len(streams)==1
    info=streams[0];assert info.get('color_range','unknown') in ('tv','unknown')
    assert {k:v for k,v in info.items() if k!='color_range'}=={'codec_name':'rawvideo','codec_type':'video','width':width,'height':height,'pix_fmt':'nv12'},info
    receipt(out.name+'.json',{'frames':count,'distinct_raw_frames':len(seen),'width':width,'height':height,'black_border_rows':bar,
                            'silent':True,'codec':'rawvideo','pixel_format':'nv12','color_range':info.get('color_range','unknown'),
                            'sha256':hashlib.sha256(out.read_bytes()).hexdigest(),'bytes':out.stat().st_size})
    return out
try:
    first=generate('mixed-red.mkv',320,128,20,(210,18,12))
    second=generate_nv12()
    base=P.Path('/weston');modules=base/'lib/libweston-17'
    we=env_for('weston')
    we.update(LD_LIBRARY_PATH=f'{base}/lib:{base}/lib/weston',
        WESTON_MODULE_MAP=f'headless-backend.so={modules}/headless-backend.so;pixman-renderer.so={modules}/pixman-renderer.so;kiosk-shell.so={base}/lib/weston/kiosk-shell.so')
    host=launch([base/'bin/weston','--backend=headless','--renderer=pixman','--shell=kiosk','--socket=vid-parent',
                 '--width=640','--height=360','--no-config','--idle-time=0',f'--log={root}/weston-native.log'],we,'weston')
    wait(lambda:host.poll() is None and (runtime/'vid-parent').is_socket(),'private parent')
    wm=launch(['/fixture/bin/mywm'],dict(env_for('wm'),WAYLAND_DISPLAY='vid-parent'),'wm')
    def ready_wm():
        alive(host,wm)
        hits=re.findall(r'mywm nested socket: ([^\s]+)',logtext('wm'))
        return hits[0] if len(hits)==1 and re.fullmatch(r'[A-Za-z0-9_.-]+',hits[0]) and (runtime/f'mywm-{hits[0]}.ctl').is_socket() else None
    display=wait(ready_wm,'private nested compositor')
    ctl=runtime/f'mywm-{display}.ctl';assert (runtime/display).is_socket()
    def ipc(action,**kw):
        with socket.socket(socket.AF_UNIX,socket.SOCK_STREAM) as s:
            s.settimeout(3);s.connect(str(ctl));s.sendall(json.dumps(dict(action=action,**kw)).encode()+b'\n')
            with s.makefile('rb') as f:raw=f.readline(65537)
        assert len(raw)<=65536 and raw.endswith(b'\n')
        r=json.loads(raw);assert r['ok'],r
        return r['result']
    def mapped():return {w['id']:w for w in ipc('windows') if w.get('rect')}
    assert not mapped()
    ev=dict(env_for('vid'),WAYLAND_DISPLAY=display,QT_QPA_PLATFORM='wayland',QT_SCALE_FACTOR='1',
        QT_WAYLAND_DISABLE_WINDOWDECORATION='1',WAYLAND_DEBUG='client',MYVID_HWDEC='software',
        MYVID_ISOLATED_TEST='1',MYVID_PRIVATE_HIDDEN_QUEUE='1',MYVID_MIXED_LIFECYCLE_TEST='1',
        MYVID_HIDDEN_QUEUE_ROOT=str(media),MYVID_HIDDEN_QUEUE_EXTERNAL=str(second))
    player=launch(['/fixture/stage/usr/bin/myvid','--self-test',first],ev,'player')
    def current_window():
        alive(host,wm,player)
        wins=mapped();assert len(wins)<=1,wins
        return next(iter(wins.values())) if wins else None
    initial=wait(current_window,'one mapped package client')
    ident=initial['id'];workspace=initial['workspace'];assert isinstance(workspace,int) and initial['bank']=='normal'
    # Client requested actual fullscreen; require viewport from native rect
    # and the self-test's exact edge geometry, not a synthetic Qt exposure.
    def marker(text,seconds=20):
        def found():
            alive(host,wm,player)
            return text in logtext('player')
        wait(found,text,seconds)
    marker('AMBIENT_HIDDEN_QUEUE_READY hide',25)
    before=mapped();assert set(before)=={ident} and before[ident]['workspace']==workspace
    assert before[ident]['rect'][2:]==[640,360],before
    # Use an ordinary same-bank workspace, no experimental seat or
    # direct visibility override; compositor controls real native exposure.
    other=1 if workspace==0 else 0
    ipc('workspace',workspace=other)
    def hidden():
        alive(host,wm,player)
        allwins=ipc('windows')
        return not mapped() and any(w['id']==ident and w['workspace']==workspace and w['rect'] is None for w in allwins)
    wait(hidden,'same native client becomes hidden')
    marker('AMBIENT_HIDDEN_QUEUE_READY show',20)
    assert not mapped()
    ipc('workspace',workspace=workspace)
    def revealed():
        alive(host,wm,player)
        now=mapped();return now.get(ident) if set(now)=={ident} and now[ident]['rect']==before[ident]['rect'] else None
    visible=wait(revealed,'same native window/geometry restored')
    marker('AMBIENT_HIDDEN_QUEUE_READY resize',20)
    # Exact real WM54 IPC geometry action (src/ipc.rs blob 8d79bd47).
    # The compositor, never the fixture, delivers native client configure.
    ipc('fullscreen',id=ident,enabled=False)
    ipc('geometry',id=ident,x=80,y=20,width=480,height=320)
    def resized():
        alive(host,wm,player)
        now=mapped();assert set(now)=={ident},now
        w=now[ident]
        return w if w.get('floating') and w['workspace']==workspace and w['rect']==[80,20,480,320] else None
    actual_resize=wait(resized,'actual same-client changed compositor geometry')
    marker('AMBIENT_MIXED_REPROJECT_PASS',20)
    assert player.wait(timeout=25)==0,logtext('player')
    trace=logtext('player')
    for pattern in (r'^AMBIENT_HIDDEN_QUEUE_SOURCE .* confidence=24 target=640x360 .*$',r'^AMBIENT_HIDDEN_QUEUE_HIDDEN_PASS bytes=1312 .*$',r'^AMBIENT_HIDDEN_QUEUE_REVEAL_PASS .*bytes=1312 .*$',r'^AMBIENT_HIDDEN_QUEUE_SWITCH_PASS .*$',r'^AMBIENT_HIDDEN_QUEUE PASS .*$',r'^AMBIENT_HIDDEN_QUEUE_READY hide$',r'^AMBIENT_HIDDEN_QUEUE_READY show$',r'^AMBIENT_HIDDEN_QUEUE_READY resize$',r'^AMBIENT_MIXED_REPROJECT_PASS .* old_target=640x360 target=480x320 .* confidence=24 bytes=1312 .*$',r'^AMBIENT_MIXED_QUEUE_PASS .* confidence=24 layout=NV12 raster=320x144 .*$'):
        assert len(re.findall(pattern,trace,re.M))==1,pattern
    wait(lambda:not mapped(),'private player retired')
    receipt('native-exposure.json',{'window_id':ident,'workspace':workspace,'hidden_workspace':other,
        'before_rect':before[ident]['rect'],'after_rect':visible['rect'],'resized_rect':actual_resize['rect'],'same_window':True,'status':0,
        'synthetic_silent_rgb':True,'synthetic_silent_nv12':True})
    print('VID86_NATIVE_SYNTHETIC_MIXED_LIFECYCLE_PASS',flush=True)
finally:
    for p in reversed(children):stop(p)
    for f in logs:f.close()
