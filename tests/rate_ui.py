#!/usr/bin/env python3
"""Actual Qt swap/audio progression across live MPRIS rate changes.

Run only in tests/sandbox.sh wayland with private muted audio. The actor
regression additionally checks every adjacent decoded/presented frame.
"""
import argparse,json,os,pathlib,re,subprocess,tempfile,time
R=pathlib.Path(__file__).resolve().parents[1]
p=argparse.ArgumentParser(description=__doc__)
p.add_argument("--binary",type=pathlib.Path,default=R/"build/myvid")
p.add_argument("--fps",type=int,choices=[24,60],nargs="+",default=[24,60])
a=p.parse_args()
assert os.getenv("MYVID_ISOLATED_TEST")=="1" and os.getenv("PULSE_SINK")=="myvid_null"
assert subprocess.check_output(["pactl","get-sink-mute","myvid_null"],text=True).strip()=="Mute: yes"
(R/".tmp").mkdir(exist_ok=True)
with tempfile.TemporaryDirectory(prefix="rate-ui-",dir=R/".tmp") as d:
    root=pathlib.Path(d)
    for fps in a.fps:
        clip=root/f"rate-{fps}.mp4"
        subprocess.run(["ffmpeg","-nostdin","-hide_banner","-loglevel","error","-f","lavfi","-i",f"testsrc2=size=320x180:rate={fps}",
                        "-f","lavfi","-i","sine=frequency=440:sample_rate=48000","-t","12","-threads","1",
                        "-c:v","libx264","-preset","ultrafast","-c:a","aac",str(clip)],check=True)
        env=dict(os.environ,MYVID_HWDEC="software",LIBGL_ALWAYS_SOFTWARE="1",LP_NUM_THREADS="1",CUDA_VISIBLE_DEVICES="-1",
                 MYVID_AUDIO_CLOCK_DIAGNOSTICS="1",__EGL_VENDOR_LIBRARY_FILENAMES="/usr/share/glvnd/egl_vendor.d/50_mesa.json")
        with (root/f"gui-{fps}.log").open("w") as log:
            proc=subprocess.Popen([str(a.binary.resolve()),str(clip)],env=env,stdout=log,stderr=log)
            service=f"org.mpris.MediaPlayer2.myvid.instance{proc.pid}"
            base=["gdbus","call","--session","--dest",service,"--object-path","/org/mpris/MediaPlayer2","--method"]
            def stats():
                text=subprocess.check_output(base+["org.myvid.Diagnostics.GetPlaybackStats"],text=True,stderr=subprocess.DEVNULL,timeout=3)
                fields=dict(re.findall(r"'([^']+)': <(?:u?int64 |double )?'?([^>']*)'?>",text))
                return fields
            def number(s,k):return float(s.get(k) or 0)
            def wait(fn,limit=5):
                end=time.monotonic()+limit
                while time.monotonic()<end:
                    assert proc.poll() is None
                    try:
                        value=stats()
                        if fn(value):return value
                    except subprocess.CalledProcessError:pass
                    time.sleep(.03)
                raise AssertionError("private Qt player did not reach expected state")
            try:
                before=wait(lambda s:number(s,"unique-swaps")>8 and number(s,"played-audio-frames")>16000)
                serial=number(before,"serial");seeks=number(before,"seek-count");samples=[]
                # Never ask a 60fps source to exceed a 60Hz output in this
                # visual gate. The actor test independently covers 2x at
                # both rates, without a physical refresh-rate ceiling.
                rates=[1.5,.75,1.8,.6,1.0] if fps==24 else [.75,.5,.9,.6,1.0]
                last=before;last_audio=time.monotonic();last_video=last_audio;max_audio=0.;max_video=0.
                for rate in rates:
                    subprocess.check_call(base+["org.freedesktop.DBus.Properties.Set","org.mpris.MediaPlayer2.Player","Rate",f"<double {rate}>"],stdout=subprocess.DEVNULL)
                    end=time.monotonic()+.45
                    while time.monotonic()<end:
                        s=stats();now=time.monotonic()
                        assert number(s,"serial")==serial and number(s,"seek-count")==seeks,s
                        assert s.get("pause")=="no",s
                        assert number(s,"played-audio-frames")>=number(last,"played-audio-frames"),s
                        assert number(s,"unique-swaps")>=number(last,"unique-swaps"),s
                        if number(s,"played-audio-frames")>number(last,"played-audio-frames"):
                            max_audio=max(max_audio,now-last_audio);last_audio=now
                        if number(s,"unique-swaps")>number(last,"unique-swaps"):
                            max_video=max(max_video,now-last_video);last_video=now
                        assert now-last_audio<.20 and now-last_video<.22,("rate-induced progress stall",s)
                        last=s;samples.append(s);time.sleep(.025)
                after=wait(lambda s:abs(number(s,"speed")-1.0)<.001 and number(s,"unique-swaps")>number(before,"unique-swaps")+16)
                assert number(after,"seek-count")==seeks
                assert number(after,"played-audio-frames")>number(before,"played-audio-frames")+32000
                assert number(after,"max-unique-swap-gap-ms")<=max(number(before,"max-unique-swap-gap-ms"),180),after
                print("RATE_GUI",json.dumps({"fps":fps,"before":before,"after":after,"max_sampled_audio_gap_ms":round(max_audio*1000,2),"max_sampled_swap_gap_ms":round(max_video*1000,2),"samples":len(samples)}),flush=True)
            finally:
                proc.terminate()
                try:proc.wait(timeout=3)
                except subprocess.TimeoutExpired:proc.kill();proc.wait()
