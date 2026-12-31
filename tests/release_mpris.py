#!/usr/bin/env python3
"""Ordinary release MPRIS/queue smoke. Run through tests/sandbox.sh wayland.

Pass the exact normal binary and optionally a fresh private receipt directory.
Uses silent generated local media and one loopback origin; never live audio,
the desktop's D-Bus session, user media or hardware decode.
"""
import os, pathlib, re, subprocess, sys, tempfile, time, http.server, threading
assert os.environ["MYVID_ISOLATED_TEST"] == "1"
assert os.environ["QT_QPA_PLATFORM"] == "wayland"
assert "DBUS_SESSION_BUS_ADDRESS" in os.environ and "no-system-bus" in os.environ["DBUS_SYSTEM_BUS_ADDRESS"]
binary = pathlib.Path(sys.argv[1]).resolve(strict=True)
root = pathlib.Path(sys.argv[2] if len(sys.argv)>2 else os.environ["TMPDIR"]).resolve(strict=True)
def wait(predicate, why, timeout=12):
    stop=time.monotonic()+timeout
    last=None
    while time.monotonic()<stop:
        try:
            last=predicate()
            if last: return last
        except (subprocess.CalledProcessError, ValueError): pass
        time.sleep(.1)
    raise AssertionError(f"{why}: {last}")
def run(args,**kw):
    return subprocess.run(args, check=True, text=True, capture_output=True,timeout=8, **kw).stdout
with tempfile.TemporaryDirectory(prefix="owned-media-",dir=os.environ["TMPDIR"]) as temp:
    tmp=pathlib.Path(temp)
    clips=[]
    for index in range(2):
        clip=tmp/f"owned-{index}.mp4"
        subprocess.run(["ffmpeg","-nostdin","-hide_banner","-loglevel","error",
                        "-f","lavfi","-i",f"testsrc2=size=320x180:rate=24",
                        "-f","lavfi","-i","anullsrc=r=48000:cl=mono",
                        "-t","12","-c:v","libx264","-preset","ultrafast","-threads","1",
                        "-metadata",f"title=Owned fixture {index}","-pix_fmt","yuv420p",
                        "-c:a","aac",str(clip)],check=True,timeout=15)
        clips.append(clip)
    data=clips[1].read_bytes()
    requests=[]
    requested,release,expired=threading.Event(),threading.Event(),threading.Event()
    class Origin(http.server.BaseHTTPRequestHandler):
        def log_message(self,*_): pass
        def respond(self, head):
            if self.path!="/owned-1.mp4":
                self.send_error(404); return
            requests.append((self.command,self.headers.get("Range")))
            requested.set()
            if not release.wait(8):
                expired.set()
                self.send_error(504)
                return
            start,end=0,len(data)-1
            rng=self.headers.get("Range")
            if rng:
                match=re.fullmatch(r"bytes=(\d+)-(\d*)",rng)
                if not match:
                    self.send_error(416);return
                start=int(match[1]);end=min(end,int(match[2])) if match[2] else end
                if start>end:
                    self.send_error(416);return
            self.send_response(206 if rng else 200)
            self.send_header("Content-Type","video/mp4")
            self.send_header("Accept-Ranges","bytes")
            self.send_header("ETag",'"owned-myvid-test"')
            self.send_header("Content-Length",str(end-start+1))
            if rng:self.send_header("Content-Range",f"bytes {start}-{end}/{len(data)}")
            self.end_headers()
            if not head:
                try:self.wfile.write(data[start:end+1])
                except (BrokenPipeError,ConnectionResetError):pass
        def do_GET(self):self.respond(False)
        def do_HEAD(self):self.respond(True)
    server=http.server.ThreadingHTTPServer(("127.0.0.1",0),Origin)
    worker=threading.Thread(target=server.serve_forever,daemon=True)
    worker.start()
    uri=f"http://127.0.0.1:{server.server_port}/owned-1.mp4"
    env=dict(os.environ, WAYLAND_DEBUG="client", MYVID_HWDEC="software",
             LIBGL_ALWAYS_SOFTWARE="1", CUDA_VISIBLE_DEVICES="-1",
             LP_NUM_THREADS="1", MYVID_TEST_FRAME=str(tmp/"forbidden.png"),
             MYVID_UI_PROFILE="1", MYVID_STARTUP_PROFILE="1",
             MYVID_TEST_POPUP=str(tmp/"forbidden-popup.png"),MYVID_HEADLESS_TEST="1")
    mesa=pathlib.Path("/usr/share/glvnd/egl_vendor.d/50_mesa.json")
    if mesa.exists(): env["__EGL_VENDOR_LIBRARY_FILENAMES"]=str(mesa)
    trace=root/"ordinary-wayland.log"
    with trace.open("x") as stderr:
        process=subprocess.Popen([str(binary),str(clips[0])],stdout=subprocess.DEVNULL,stderr=stderr,env=env)
        service=f"org.mpris.MediaPlayer2.myvid.instance{process.pid}"
        path="/org/mpris/MediaPlayer2"
        iface="org.mpris.MediaPlayer2.Player"
        def call(method,*args, check=True):
            return subprocess.run(["gdbus","call","--session","--dest",service,"--object-path",path,"--method",method,*map(str,args)],
                                  check=check,text=True,capture_output=True,timeout=4)
        def setpos(track, at):
            return subprocess.run(["busctl","--address="+os.environ["DBUS_SESSION_BUS_ADDRESS"],
                "call",service,path,iface,"SetPosition","ox",track,str(at)],
                check=True,text=True,capture_output=True,timeout=4)
        def prop(key):
            return call("org.freedesktop.DBus.Properties.Get",iface,key).stdout
        def status(): return prop("PlaybackStatus").strip()
        def check_control(key,level):
            actual=prop(key)
            assert abs(float(actual.split("<")[1].split(">")[0])-level)<.001,(level,actual)
        def pos(): return int(re.search(r"int64 (-?\d+)",prop("Position")).group(1))
        def track():
            match=re.search(r"objectpath '([^']+)'",prop("Metadata"))
            return match.group(1) if match else None
        def playing():
            return "'Playing'" in status() and pos()>450000
        try:
            wait(playing,"native MPRIS initial playback")
            first=wait(track,"initial loaded track")
            print("PLAY initial",first,"position",pos(),flush=True)
            introspection=run(["gdbus","introspect","--session","--dest",service,"--object-path",path])
            assert "org.myvid.Queue" in introspection
            assert "org.myvid.Diagnostics" not in introspection
            assert re.search(r"SetPosition\(in\s+o\s+",introspection), introspection
            print("INTROSPECT public methods and typed seek; QA interface absent",flush=True)
            denied=call("org.myvid.Diagnostics.GetPlaybackStats",check=False)
            assert denied.returncode != 0, denied.stdout
            call(iface+".Pause")
            wait(lambda:"'Paused'" in status(),"actual Pause")
            p=pos()
            time.sleep(.35)
            assert abs(pos()-p)<150000,(p,pos())
            call(iface+".SetPosition",first,"2600000")
            wait(lambda:abs(pos()-2600000)<160000,"actual paused exact seek")
            print("PAUSE/SEEK",pos(),flush=True)
            call(iface+".Play")
            wait(lambda:"'Playing'" in status() and pos()>2900000,"actual resume")
            second=subprocess.run([str(binary),uri],env=env,stdout=subprocess.DEVNULL,stderr=subprocess.PIPE,timeout=8)
            assert second.returncode==0, second.stderr[-1000:]
            wait(lambda:"true" in prop("CanGoNext"),"ordinary second launch enqueues")
            assert not requests,requests
            call(iface+".Next")
            assert requested.wait(6), "queue never requested the remote item"
            # No headers or bytes are available. Require a control round trip
            # before releasing the origin, including the observable new value.
            for key,level in (("Volume",0.17),("Volume",0.23),("Volume",0.11),
                              ("Rate",1.4),("Rate",0.8),("Rate",1.0)):
                start=time.monotonic()
                call("org.freedesktop.DBus.Properties.Set",iface,key,f"<{level}>")
                check_control(key,level)
                assert not expired.is_set()
                print("HELD HTTP",key,"feedback ms",round((time.monotonic()-start)*1000,1),flush=True)
            release.set()
            wait(lambda:(current:=track()) and current!=first and "'Playing'" in status() and pos()>300000 and any(method=="GET" for method,_ in requests),"actual next remote queue item")
            second_id=track()
            check_control("Volume",0.11)
            check_control("Rate",1.0)
            print("NEXT remote",second_id,"position",pos(),"requests",requests,flush=True)
            call(iface+".Pause")
            wait(lambda:"'Paused'" in status(),"pause second")
            old=pos()
            setpos(first,9000000)
            time.sleep(.3)
            assert abs(pos()-old)<160000, (old,pos())
            setpos(second_id,1600000)
            wait(lambda:abs(pos()-1600000)<160000,"second valid exact seek")
            call(iface+".Stop")
            wait(lambda:"'Stopped'" in status(),"stop")
            call("org.mpris.MediaPlayer2.Quit")
            assert process.wait(timeout=8)==0
            assert not (tmp/"forbidden.png").exists()
            assert not (tmp/"forbidden-popup.png").exists()
            print("PASS: ordinary play, pause, exact seek, resume, CLI enqueue, next, stale seek rejection, valid next seek, stop, quit; no QA interface/screenshots",flush=True)
        finally:
            release.set()
            if process.poll() is None:
                process.terminate()
                try: process.wait(timeout=3)
                except subprocess.TimeoutExpired: process.kill();process.wait()
            server.shutdown();server.server_close();worker.join(timeout=3)
    wire=trace.read_text(errors="replace")
    assert "wl_surface" in wire and ".commit(" in wire and "xdg_surface" in wire, "no real Wayland surface commit"
    assert "UI timer lateness" not in wire and "Window show returned" not in wire
    print("PASS: genuine normal Wayland surface commits and QA profile variables inert",flush=True)
