#!/usr/bin/env python3
"""Blank launch, real clipboard seat, and native xdg surface identity.

Run within the private Xvfb/nested MyWM fixture, never the desktop.
Pass --baseline to prove detection of Qt's late GL surface recreation.
"""
import argparse
import functools
import http.server
import json
import os
import pathlib
import re
import shutil
import socket
import subprocess
import threading
import time

ap = argparse.ArgumentParser(description=__doc__)
ap.add_argument("binary", type=pathlib.Path)
ap.add_argument("clip", type=pathlib.Path)
ap.add_argument("--baseline", action="store_true")
ap.add_argument("--idle-only", action="store_true")
ap.add_argument("--intel-idle", action="store_true")
ap.add_argument("--native-host", action="store_true")
ap.add_argument("--capture", action="store_true", help="capture the visible private player before and during an actual popup")
args = ap.parse_args()
rt = pathlib.Path(os.environ["XDG_RUNTIME_DIR"]).resolve()
ctl = pathlib.Path(os.environ["MYWM_FIXTURE_CTL"]).resolve()
assert os.environ.get("MYVID_ISOLATED_TEST") == "1"
assert os.environ.get("PULSE_SINK") == "myvid_null"
assert ctl.is_relative_to(rt) and ctl.is_socket()
assert not any(pathlib.Path(p).exists() for p in ("/dev/nvidiactl", "/dev/snd"))
if args.intel_idle:
    assert args.idle_only
    assert {p.name for p in pathlib.Path("/dev/dri").iterdir()} == {"renderD128"}
else:
    assert not pathlib.Path("/dev/dri").exists()
assert subprocess.check_output(["pactl", "get-sink-mute", "myvid_null"], text=True).strip() == "Mute: yes"
wheel, clipboard = (os.environ[k] for k in ("MYWM_FIXTURE_WHEEL", "MYWM_FIXTURE_CLIPBOARD"))
processes = []


def ipc(action, **fields):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
        sock.settimeout(3)
        sock.connect(str(ctl))
        sock.sendall(json.dumps(dict(action=action, **fields)).encode() + b"\n")
        reply = json.loads(sock.makefile().readline())
        assert reply["ok"], reply
        return reply["result"]


def windows():
    return {w["id"]: w for w in ipc("windows")}


def visible(w):
    rect = w.get("rect")
    return rect and rect[2] > 0 and rect[3] > 0


def wait(fn, seconds=12):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        value = fn()
        if value:
            return value
        time.sleep(.05)
    raise AssertionError("private first-paste fixture timeout")


def launch(argv, log, env=None):
    with log.open("w") as stream:
        proc = subprocess.Popen(argv, env=env, stdout=stream, stderr=subprocess.STDOUT)
    processes.append(proc)
    return proc


def focus(id):
    ipc("focus", id=id)
    time.sleep(.2)
    x, y, w, h = wait(lambda: windows().get(id, {}).get("rect"))
    subprocess.check_call([wheel, str(x+w//2), str(y+h//2), "1", "1"])
    time.sleep(.15)


def capture_player(id, label):
    x, y, w, h = wait(lambda: windows().get(id, {}).get("rect"))
    cid = ipc("screenshot")["capture_id"]
    path = pathlib.Path(wait(lambda: ipc("screenshot_result", capture_id=cid).get("path"))).resolve()
    assert path.is_relative_to(rt.parent.resolve()), path
    out = rt / (label + ".png")
    subprocess.run(["ffmpeg", "-nostdin", "-hide_banner", "-loglevel", "error", "-threads", "1",
                    "-i", str(path), "-vf", f"crop={w}:{h}:{x}:{y}", "-frames:v", "1", str(out)], check=True)
    print("CAPTURE", label, out, [x, y, w, h], flush=True)


def popup_capture(id):
    if not args.capture:
        return
    # Keep only the latest real clipboard owner; equalize the tiling
    # cohort across both variants, including the baseline's new window ID.
    for old in processes[1:-1]:
        if old.poll() is None:
            old.terminate()
            old.wait(timeout=3)
    wait(lambda: sum(bool(visible(w)) for w in windows().values()) == 2)
    focus(id)
    time.sleep(1.1)
    capture_player(id, "normal")
    subprocess.check_call([wheel, "ctrl-shift-v"])
    time.sleep(.6)
    capture_player(id, "popup")

def offer(text):
    before = set(windows())
    log = rt / f"clipboard{len(processes)}.log"
    launch([clipboard, text], log)
    sender = wait(lambda: next((w for w in windows().values()
                               if w["id"] not in before and visible(w)), None))
    focus(sender["id"])
    wait(lambda: "CLIPBOARD_SET" in log.read_text())


def call(method, *values):
    return subprocess.check_output(["gdbus", "call", "--session", "--timeout", "2",
                                    "--dest", bus, "--object-path", "/org/mpris/MediaPlayer2",
                                    "--method", method, *values], text=True,
                                   stderr=subprocess.DEVNULL, timeout=3)


def stats():
    assert player.poll() is None
    try:
        text = call("org.myvid.Diagnostics.GetPlaybackStats")
    except (subprocess.CalledProcessError, subprocess.TimeoutExpired):
        return {}
    return dict(re.findall(r"'([^']+)': <(?:u?int64 |double )?'?([^>']*)'?>", text))


def number(s, key):
    return float(s.get(key, "") or 0)


def sample_resources():
    proc = pathlib.Path(f"/proc/{player.pid}")
    mem = {k: int(v) for k, v in re.findall(r"^(Rss|Pss|Pss_Anon|Pss_File|Pss_Shmem|Private_Dirty|Private_Clean):\s+(\d+) kB", (proc / "smaps_rollup").read_text(), re.M)}
    fields = (proc / "stat").read_text().rsplit(")", 1)[1].split()
    mem.update(cpu_ticks=int(fields[11]) + int(fields[12]), minor_faults=int(fields[7]),
               major_faults=int(fields[9]), thread_count=int(fields[17]))
    if args.intel_idle:
        nodes = []
        for fd in (proc / "fd").iterdir():
            try:
                node = os.readlink(fd)
            except FileNotFoundError:
                continue
            if node.startswith("/dev/dri/"):
                nodes.append(node)
        mem["render_nodes"] = sorted(set(nodes))
    return mem


# Match only role-bearing surfaces, not harmless QWindow cursor/subsurfaces.
surface_re = re.compile(r"xdg_wm_base[@#]\d+\.get_xdg_surface\(new id xdg_surface[@#](\d+), wl_surface[@#](\d+)\)")
toplevel_re = re.compile(r"xdg_surface[@#](\d+)\.get_toplevel\(new id xdg_toplevel[@#](\d+)\)")
attach_re = re.compile(r"wl_surface[@#](\d+)\.attach\(([^,]+),")
commit_re = re.compile(r"wl_surface[@#](\d+)\.commit\(")


def mapped_roles(text):
    surfaces, toplevels, attached, mapped = {}, {}, {}, {}
    for i, line in enumerate(text.splitlines()):
        if m := surface_re.search(line):
            surfaces[m[1]] = m[2]
        if m := toplevel_re.search(line):
            toplevels[surfaces[m[1]]] = (m[1], m[2])
        if m := attach_re.search(line):
            attached[m[1]] = not (m[2] in ("nil", "null", "(nil)", "NULL") or m[2].endswith(("@0", "#0")))
        if m := commit_re.search(line):
            if m[1] in attached:
                if attached.pop(m[1]) and m[1] in toplevels:
                    mapped[m[1]] = (*toplevels[m[1]], i)
                elif m[1] in mapped:
                    mapped.pop(m[1])
        if m := re.search(r"wl_surface[@#](\d+)\.destroy\(", line):
            mapped.pop(m[1], None)
    return mapped


def retirement(text, role):
    surface, shell, top = role
    events = []
    pending_null = None
    for line in text.splitlines():
        if toplevel_re.search(line):
            events.append(("new toplevel", line))
        if any(re.search(rf"{kind}[@#]{id}\.destroy\(", line) for kind, id in
               (("wl_surface", surface), ("xdg_surface", shell), ("xdg_toplevel", top))):
            events.append(("destroy", line))
        if (m := attach_re.search(line)) and m[1] == surface:
            pending_null = line if m[2] in ("nil", "null", "(nil)", "NULL") or m[2].endswith(("@0", "#0")) else None
        if (m := commit_re.search(line)) and m[1] == surface:
            if pending_null:
                events.append(("null-buffer unmap", pending_null))
            pending_null = None
    return events


def live_subsurfaces(text, parent):
    # Qt can retire an initial SHM child before its EGL child maps. Count
    # the live subsurface relations, rather than every historical ID.
    created = {}
    for line in text.splitlines():
        if m := re.search(r"wl_subcompositor[@#]\d+\.get_subsurface\(new id wl_subsurface[@#](\d+), wl_surface[@#](\d+), wl_surface[@#](\d+)\)", line):
            created[m[1]] = (m[2], m[3])
        if m := re.search(r"wl_subsurface[@#](\d+)\.destroy\(", line):
            created.pop(m[1], None)
    return sorted(s for s, p in created.values() if p == parent)


def attached_buffer_shapes(text, surfaces):
    # In this software-only fixture EGL and raster both present wl_shm
    # buffers. Report observed current committed buffer capacities, not
    # all allocated pool bytes, compositor imports or physical VRAM.
    buffers, pending, current = {}, {}, {}
    for line in text.splitlines():
        if m := re.search(r"wl_shm_pool[@#]\d+\.create_buffer\(new id wl_buffer[@#](\d+), \d+, (\d+), (\d+), (\d+), (\d+)\)", line):
            buffers[m[1]] = dict(width=int(m[2]), height=int(m[3]),
                                 stride=int(m[4]), bytes=int(m[3])*int(m[4]),
                                 format=int(m[5]))
        if m := attach_re.search(line):
            found = re.fullmatch(r"wl_buffer[@#](\d+)", m[2])
            pending[m[1]] = buffers.get(found[1]) if found else None
        if (m := commit_re.search(line)) and m[1] in pending:
            current[m[1]] = pending.pop(m[1])
        if m := re.search(r"wl_surface[@#](\d+)\.destroy\(", line):
            current.pop(m[1], None)
    return {s: current.get(s) for s in surfaces}

class Quiet(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *_):
        pass


httpdir = rt / "first-paste-http"
httpdir.mkdir()
for name in ("first.mp4", "second.mp4"):
    shutil.copyfile(args.clip, httpdir / name)
server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), functools.partial(Quiet, directory=httpdir))
threading.Thread(target=server.serve_forever, daemon=True).start()
url = f"http://127.0.0.1:{server.server_port}/"
log = rt / "first-paste.log"
try:
    env = dict(os.environ, MYVID_HWDEC="software", CUDA_VISIBLE_DEVICES="-1",
               MYVID_VAAPI_RENDER_NODE="/nonexistent", GALLIUM_DRIVER="llvmpipe",
               WAYLAND_DEBUG="client", MYVID_TEST_FIRST_PASTE="1")
    if args.intel_idle:
        env.pop("LIBGL_ALWAYS_SOFTWARE", None)
        env.pop("GALLIUM_DRIVER", None)
        env["DRI_PRIME"] = "0"
    before = set(windows())
    player = launch([str(args.binary.resolve())], log, env)
    bus = f"org.mpris.MediaPlayer2.myvid.instance{player.pid}"
    original = wait(lambda: next((w for w in windows().values()
                                  if w["id"] not in before and visible(w) and w["focused"]), None))
    wait(stats)
    time.sleep(1)
    idle = stats()
    assert number(idle, "decoded-video-frames") == number(idle, "unique-swaps") == 0, idle
    if not args.baseline:
        assert idle["first-paste-prepared-idle"] == "true", idle
    mapped = mapped_roles(log.read_text(errors="replace"))
    assert len(mapped) == 1, mapped
    initial_surface, (shell, top, _) = next(iter(mapped.items()))
    role = (initial_surface, shell, top)
    idle_buffer = attached_buffer_shapes(log.read_text(errors="replace"), [initial_surface])
    print("IDLE_COMMITTED_SHM", idle_buffer, flush=True)
    if args.native_host:
        # Wayland wl_shm ARGB8888 (0) is premultiplied alpha. The SHM
        # backing store remains raster but must not lie about its blend.
        assert idle_buffer[initial_surface]["format"] == 0, idle_buffer
    mark = len(log.read_text(errors="replace"))
    first_sample = sample_resources()
    if args.idle_only:
        time.sleep(3)
        last_sample = sample_resources()
        idle2 = stats()
        assert number(idle2, "decoded-video-frames") == number(idle2, "unique-swaps") == 0, idle2
        if not args.baseline:
            assert idle2["first-paste-prepared-idle"] == "true", idle2
        trace = log.read_text(errors="replace")[mark:]
        print("IDLE_SAMPLE", json.dumps(dict(
            baseline=args.baseline, intel=args.intel_idle, first=first_sample, last=last_sample,
            commits=sum(m[1] == initial_surface for m in commit_re.finditer(trace)),
            cpu_tick_hz=os.sysconf("SC_CLK_TCK"), window=original)), flush=True)
        assert not retirement(trace, role)
        call("org.mpris.MediaPlayer2.Quit")
        assert player.wait(timeout=5) == 0
        raise SystemExit(0)
    print("IDLE_MEMORY KiB", first_sample, "window", original, flush=True)
    if args.capture:
        capture_player(original["id"], "idle")

    # A rejected clipboard must not activate the hidden GL widget.
    offer("not a media URL")
    focus(original["id"])
    subprocess.check_call([wheel, "ctrl-v"])
    time.sleep(.25)
    rejected = stats()
    assert number(rejected, "unique-swaps") == 0
    if not args.baseline:
        assert rejected["first-paste-prepared-idle"] == "true", rejected
    assert not retirement(log.read_text(errors="replace")[mark:], role)

    offer(url + "first.mp4")
    focus(original["id"])
    before_first = set(windows())
    subprocess.check_call([wheel, "ctrl-v"])
    first = wait(lambda: (s if number(s := stats(), "unique-swaps") >= 3 else None), 20)
    serial = number(first, "serial")
    events = retirement(log.read_text(errors="replace")[mark:], role)
    print("FIRST PRESENT", first["unique-swaps"], "serial", serial,
          "native retirement", events, "original", role, flush=True)
    if args.baseline:
        assert events, "baseline did not detect native recreation"
        # Also sample baseline's established playback after identical
        # clipboard/queue operations, not during a transient startup.
        replacement = wait(lambda: next((w for w in windows().values()
                                         if w["id"] not in before_first and visible(w)), None))
        offer(url + "first.mp4\n" + url + "second.mp4\n" + url + "second.mp4")
        focus(replacement["id"])
        subprocess.check_call([wheel, "ctrl-v"])
        wait(lambda: "true" in call("org.freedesktop.DBus.Properties.Get",
                                    "org.mpris.MediaPlayer2.Player", "CanGoNext"))
        assert number(stats(), "serial") == serial
        wait(lambda: number(stats(), "unique-swaps") > number(first, "unique-swaps") + 3)
        print("ACTIVE_MEMORY KiB", sample_resources(), "replacement window", replacement, flush=True)
        active_trace = log.read_text(errors="replace")
        surfaces = mapped_roles(active_trace)
        print("ACTIVE_COMMITTED_SHM", attached_buffer_shapes(active_trace, surfaces), flush=True)
        popup_capture(replacement["id"])
        call("org.mpris.MediaPlayer2.Quit")
        assert player.wait(timeout=5) == 0
        print("BASELINE native recreation detected", flush=True)
    else:
        assert not events, events
        current = windows()[original["id"]]
        assert current["workspace"] == original["workspace"] and current["focused"], current
        assert first["first-paste-queue-count"] == "1", first
        offer(url + "first.mp4\n" + url + "second.mp4\n" + url + "second.mp4")
        focus(original["id"])
        subprocess.check_call([wheel, "ctrl-v"])
        appended = wait(lambda: (s if (s := stats()).get("first-paste-queue-count") == "2" else None))
        assert number(appended, "serial") == serial, appended
        wait(lambda: number(stats(), "unique-swaps") > number(first, "unique-swaps") + 3)
        current = windows()[original["id"]]
        assert current["workspace"] == original["workspace"] and current["focused"], current
        assert not retirement(log.read_text(errors="replace")[mark:], role)
        active_trace = log.read_text(errors="replace")
        children = live_subsurfaces(active_trace, initial_surface)
        print("ACTIVE_MEMORY KiB", sample_resources(), "native children", children, flush=True)
        assert len(children) == int(args.native_host), children
        print("ACTIVE_COMMITTED_SHM", attached_buffer_shapes(active_trace, [initial_surface, *children]), flush=True)
        if args.native_host:
            # A fully covering opaque child can starve its parent's frame
            # callback on Weston kiosk and therefore stall both via Qt's
            # parent-exposure propagation. No opaque hint on the live child.
            child = children[0]
            created = list(re.finditer(rf"wl_compositor[@#]\d+\.create_surface\(new id wl_surface[@#]{child}\)", active_trace))
            assert created, child
            live_trace = active_trace[created[-1].start():]
            opaque = re.findall(rf"wl_surface[@#]{child}\.set_opaque_region\(([^)]+)\)", live_trace)
            assert all(region in ("nil", "null", "(nil)", "NULL") for region in opaque), opaque
        popup_capture(original["id"])
        endmark = len(log.read_text(errors="replace"))
        call("org.mpris.MediaPlayer2.Quit")
        assert player.wait(timeout=5) == 0
        assert retirement(log.read_text(errors="replace")[endmark:], role), "Quit positive control did not retire role"
        print("NATIVE FIRST PASTE PASS; same role/window through first frames, duplicate-free append, Quit control", flush=True)
finally:
    for proc in reversed(processes):
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=3)
    server.shutdown()
    server.server_close()
