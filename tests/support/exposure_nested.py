"""Drive actual xdg suspended events on a private nested MyWM.
Only run inside tests/sandbox.sh's private Weston/DBus/Pulse environment.
Optional MYVID_EXPOSURE_FOCUS_CLIENT is the MyWM synthetic v6 client.
"""
import json, os, pathlib, queue, re, signal, socket, subprocess, sys, threading, time
binary,wm_binary,fixture,evidence=map(pathlib.Path,sys.argv[1:])
assert os.environ.get("MYVID_ISOLATED_TEST")=="1"
assert os.environ.get("PULSE_SINK")=="myvid_null"
assert os.environ.get("LIBGL_ALWAYS_SOFTWARE")=="1"
root=pathlib.Path(evidence).resolve();runtime=pathlib.Path(os.environ["XDG_RUNTIME_DIR"])
home=root/"home";home.mkdir(mode=0o700)
env=dict(os.environ,HOME=str(home))
processes=[]
def launch(cmd,environment,**kw):
    p=subprocess.Popen(cmd,env=environment,start_new_session=True,**kw)
    processes.append(p);return p
def wait(pred,timeout=8):
    limit=time.monotonic()+timeout
    while time.monotonic()<limit:
        v=pred()
        if v:return v
        time.sleep(.03)
    raise AssertionError("timeout")
try:
    with (root/"wm.log").open("w") as log:
        wm=launch([str(wm_binary)],env,stdout=log,stderr=subprocess.STDOUT)
    def ready():
        m=re.search(r"mywm nested socket: ([^\s]+)",(root/"wm.log").read_text(errors="replace"))
        return m.group(1) if m and (runtime/f"mywm-{m.group(1)}.ctl").is_socket() else None
    display=wait(ready,12);ctl=runtime/f"mywm-{display}.ctl";clientenv=dict(env,WAYLAND_DISPLAY=display)
    def ipc(action,**args):
        with socket.socket(socket.AF_UNIX,socket.SOCK_STREAM) as s:
            s.settimeout(3);s.connect(str(ctl));s.sendall(json.dumps(dict(action=action,**args)).encode()+b"\n")
            result=json.loads(s.makefile().readline());assert result["ok"],result
            return result["result"]
    def windows():return {w["id"]:w for w in ipc("windows")}
    before=set(windows())
    focus_client=os.environ.get("MYVID_EXPOSURE_FOCUS_CLIENT")
    if focus_client:clientenv["MYVID_EXPOSURE_UNFOCUSED"]="1"
    player=launch([str(binary),"--self-test",str(fixture)],clientenv,stdout=subprocess.PIPE,stderr=subprocess.STDOUT,text=True,bufsize=1)
    lines=queue.Queue()
    def reader():
        with (root/"myvid.log").open("w") as log:
            for line in player.stdout:
                log.write(line);log.flush();print(line.rstrip(),flush=True)
                lines.put(line.rstrip())
        lines.put(None)
    threading.Thread(target=reader,daemon=True).start()
    ids=wait(lambda:set(windows())-before);assert len(ids)==1,ids
    vid=ids.pop();workspace=0;hidden=False
    deadline=time.monotonic()+50
    while True:
        line=lines.get(timeout=max(1,deadline-time.monotonic()))
        if line is None:break
        if line.startswith("EXPOSURE_READY unfocus"):
            assert focus_client
            old=set(windows())
            other=launch([str(pathlib.Path(focus_client).resolve()),"6"],dict(env,WAYLAND_DISPLAY=display),stdin=subprocess.PIPE,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,text=True)
            other.stdin.write("make 0\n");other.stdin.flush()
            new=wait(lambda:set(windows())-old);assert len(new)==1,new
            other_id=new.pop();ipc("focus",id=other_id)
            assert windows()[vid]["rect"] is not None
        elif line.startswith("EXPOSURE_READY hide"):
            assert not hidden
            workspace=1-workspace
            ipc("move_workspace",id=vid,workspace=workspace)
            wait(lambda:windows()[vid]["rect"] is None)
            hidden=True
        elif line.startswith("EXPOSURE_READY show"):
            assert hidden
            ipc("workspace",workspace=workspace)
            wait(lambda:windows()[vid]["rect"] is not None)
            hidden=False
    assert player.wait(timeout=3)==0,player.returncode
    assert "EXPOSURE_SELFTEST PASS" in (root/"myvid.log").read_text()
finally:
    for p in reversed(processes):
        if p.poll() is None:
            try:os.killpg(p.pid,signal.SIGTERM);p.wait(timeout=3)
            except (ProcessLookupError,subprocess.TimeoutExpired):
                try:os.killpg(p.pid,signal.SIGKILL)
                except ProcessLookupError:pass
                p.wait()
