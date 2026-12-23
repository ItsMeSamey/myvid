#!/usr/bin/env python3
"""Run under the private nested MyWM/XTest fixture, never the live desktop."""
import json
import os
import pathlib
import re
import socket
import subprocess
import sys
import time

root = pathlib.Path(os.environ["XDG_RUNTIME_DIR"])
assert os.environ.get("MYVID_ISOLATED_TEST") == "1"
assert os.environ.get("PULSE_SINK") == "myvid_null"
binary, clip = sys.argv[1:]
wheel = os.environ["MYWM_FIXTURE_WHEEL"]
factor = float(os.environ.get("MYVID_FIXTURE_WHEEL_FACTOR", "2.5"))
wire = int(factor * 120 + .5) * 20
cache = pathlib.Path(os.environ["XDG_CACHE_HOME"]) / "myvid/subtitles"
assert cache.resolve().is_relative_to(root.parent.resolve())
cache.mkdir(parents=True, exist_ok=True)
(cache / "424242.srt").write_text("1\n00:00:00,000 --> 00:00:07,000\nCached fixture subtitle\n")

def ipc(action, **args):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as sock:
        sock.settimeout(3)
        sock.connect(os.environ["MYWM_FIXTURE_CTL"])
        sock.sendall(json.dumps(dict(action=action, **args)).encode() + b"\n")
        reply = json.loads(sock.makefile().readline())
        assert reply["ok"], reply
        return reply["result"]

def wait(fn, seconds=18):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        value = fn()
        if value:
            return value
        time.sleep(.05)
    raise RuntimeError("private native panel fixture timeout")

log = root / "myvid-panel-wheel.log"
before = {w["id"] for w in ipc("windows")}
env = dict(os.environ, MYVID_SUBTITLE_SEARCH_TEST="1", MYVID_TEST_NATIVE_PANEL_WHEEL="1",
           MYVID_TEST_PANEL_WIRE=str(wire), MYVID_TEST_SUBTITLE_TITLE="Fixture Named Movie",
           XDG_CURRENT_DESKTOP="mywm", XDG_SESSION_DESKTOP="mywm")
with log.open("w") as stream:
    proc = subprocess.Popen([binary, "--self-test", clip], env=env, stdout=stream, stderr=subprocess.STDOUT)
    try:
        for phase, button in (("bottom", "5"), ("top", "4"), ("outside", "4")):
            match = wait(lambda: re.search(r"PANEL_NATIVE_READY " + phase + r" (\d+) (\d+)", log.read_text()))
            window = wait(lambda: next((w for w in ipc("windows") if w["id"] not in before and w.get("rect")), None))
            ipc("focus", id=window["id"])
            x, y, _, _ = window["rect"]
            time.sleep(.25)
            subprocess.check_call([wheel, str(x + int(match[1])), str(y + int(match[2])), button, "10"])
        assert proc.wait(timeout=15) == 0
        assert "SUBTITLE_PANEL PASS" in log.read_text()
        print(log.read_text())
    finally:
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()
        if proc.returncode:
            print(log.read_text(), file=sys.stderr)
