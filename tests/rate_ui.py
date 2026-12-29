#!/usr/bin/env python3
"""Actual Qt swap/audio progression across live MPRIS rate changes.

Run only in tests/sandbox.sh wayland with private muted audio. The actor
regression additionally checks every adjacent decoded/presented frame.
"""
import argparse,json,os,pathlib,re,subprocess,tempfile,time
R=pathlib.Path(__file__).resolve().parents[1]
p=argparse.ArgumentParser(description=__doc__)
p.add_argument("--binary",type=pathlib.Path,default=R/"build/qa/myvid")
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
                        "-f","lavfi","-i","sine=frequency=440:sample_rate=48000","-t","24","-threads","1",
                        "-c:v","libx264","-preset","ultrafast","-c:a","aac",str(clip)],check=True)
        env=dict(os.environ,MYVID_HWDEC="software",LIBGL_ALWAYS_SOFTWARE="1",LP_NUM_THREADS="1",CUDA_VISIBLE_DEVICES="-1",
                 MYVID_AUDIO_CLOCK_DIAGNOSTICS="1",__EGL_VENDOR_LIBRARY_FILENAMES="/usr/share/glvnd/egl_vendor.d/50_mesa.json")
        with (root/f"gui-{fps}.log").open("w") as log:
            proc=subprocess.Popen([str(a.binary.resolve()),str(clip)],env=env,stdout=log,stderr=log)
            service=f"org.mpris.MediaPlayer2.myvid.instance{proc.pid}"
            base=["gdbus","call","--session","--timeout","2","--dest",service,"--object-path","/org/mpris/MediaPlayer2","--method"]
            def stats():
                text=subprocess.check_output(base+["org.myvid.Diagnostics.GetPlaybackStats"],text=True,stderr=subprocess.DEVNULL,timeout=3)
                fields=dict(re.findall(r"'([^']+)': <(?:u?int64 |double )?'?([^>']*)'?>",text))
                return fields
            def number(s,k):return float(s.get(k) or 0)
            def wait(fn,limit=10):
                end=time.monotonic()+limit
                value={}
                while time.monotonic()<end:
                    assert proc.poll() is None
                    try:
                        value=stats()
                        if fn(value):return value
                    except (subprocess.CalledProcessError,subprocess.TimeoutExpired):pass
                    time.sleep(.03)
                raise AssertionError(f"private Qt player did not reach expected state: {value}")
            try:
                # The ordinary app registers MPRIS after its Qt window is
                # initialized. Do not issue a blocking auto-start call before
                # the private session bus actually has an owner.
                deadline=time.monotonic()+10
                while True:
                    owner=subprocess.check_output(["gdbus","call","--session","--timeout","1","--dest","org.freedesktop.DBus",
                        "--object-path","/org/freedesktop/DBus","--method","org.freedesktop.DBus.NameHasOwner",service],text=True,timeout=3)
                    if "true" in owner:break
                    assert proc.poll() is None and time.monotonic()<deadline,("MPRIS startup",owner)
                    time.sleep(.05)
                initial=wait(lambda s:number(s,"unique-swaps")>8 and number(s,"played-audio-frames")>16000)
                # Warm one explicit local seek, clearing the startup swap
                # maximum on the fresh presentation epoch. Rate changes
                # after this point must not perform another seek.
                subprocess.check_call(base+["org.mpris.MediaPlayer2.Player.Seek","0"],stdout=subprocess.DEVNULL)
                warm=wait(lambda s:number(s,"seek-count")==number(initial,"seek-count")+1
                           and s.get("seek-outcome")=="presented" and number(s,"unique-swaps")>number(initial,"unique-swaps")+2)
                baseline_time=time.monotonic();baseline=warm
                while time.monotonic()-baseline_time<1.1:
                    baseline=stats();time.sleep(.05)
                baseline_fps=(number(baseline,"unique-swaps")-number(warm,"unique-swaps"))/(time.monotonic()-baseline_time)
                before=baseline
                serial=number(before,"serial");seeks=number(before,"seek-count");samples=[]
                # Never ask a 60fps source to exceed a 60Hz output in this
                # visual gate. The actor test independently covers 2x at
                # both rates, without a physical refresh-rate ceiling.
                rates=[1.5,.8,2.2,.6,1.0] if fps==24 else [.75,.5,.9,.6,1.0]
                last=before;last_audio=time.monotonic();last_video=last_audio;previous_sample=last_audio
                max_audio=0.;max_video=0.;max_poll=0.;max_observed_stall=0.
                for rate in rates:
                    subprocess.check_call(base+["org.freedesktop.DBus.Properties.Set","org.mpris.MediaPlayer2.Player","Rate",f"<double {rate}>"],stdout=subprocess.DEVNULL)
                    end=time.monotonic()+.45
                    while time.monotonic()<end:
                        s=stats();now=time.monotonic()
                        max_poll=max(max_poll,now-previous_sample);previous_sample=now
                        assert number(s,"serial")==serial and number(s,"seek-count")==seeks,s
                        assert s.get("pause")=="no",s
                        assert number(s,"played-audio-frames")>=number(last,"played-audio-frames"),s
                        assert number(s,"unique-swaps")>=number(last,"unique-swaps"),s
                        if number(s,"played-audio-frames")>number(last,"played-audio-frames"):
                            max_audio=max(max_audio,now-last_audio);last_audio=now
                        if number(s,"unique-swaps")>number(last,"unique-swaps"):
                            max_video=max(max_video,now-last_video);last_video=now
                        max_observed_stall=max(max_observed_stall,now-last_audio,now-last_video)
                        assert now-last_audio<.20 and now-last_video<.22,("observed continuous progress stall",s)
                        last=s;samples.append(s);time.sleep(.025)
                after=wait(lambda s:abs(number(s,"speed")-1.0)<.001 and number(s,"unique-swaps")>number(before,"unique-swaps")+16)
                assert number(after,"seek-count")==seeks
                assert number(after,"played-audio-frames")>number(before,"played-audio-frames")+32000
                # Exact swap gap is computed inside Video, not from the
                # sampling cadence. Capacity-limited software fixtures must
                # not be described as zero-drop physical presentation.
                assert number(after,"max-unique-swap-gap-ms")<=max(number(before,"max-unique-swap-gap-ms"),180),after
                print("RATE_GUI",json.dumps({"fps":fps,"baseline_actual_fps":round(baseline_fps,2),
                    "capacity_limited":baseline_fps<fps*.85,"before":before,"after":after,
                    "new_render_drops":number(after,"dropped-video-frames")-number(before,"dropped-video-frames"),
                    "max_sampled_audio_gap_ms":round(max_audio*1000,2),"max_sampled_swap_gap_ms":round(max_video*1000,2),
                    "max_poll_ms":round(max_poll*1000,2),"max_observed_stall_ms":round(max_observed_stall*1000,2),
                    "samples":len(samples)}),flush=True)
            except BaseException:
                log.flush()
                print("RATE_GUI failure log:",(root/f"gui-{fps}.log").read_text(errors="replace")[-12000:],flush=True)
                raise
            finally:
                proc.terminate()
                try:proc.wait(timeout=3)
                except subprocess.TimeoutExpired:proc.kill();proc.wait()
