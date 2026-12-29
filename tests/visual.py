#!/usr/bin/env python3
"""Isolated graphical smoke test, never opens a window on the active desktop."""
import os
from pathlib import Path
import subprocess
import tempfile
import sys

ROOT = Path(__file__).resolve().parents[1]
(ROOT / ".tmp").mkdir(exist_ok=True)
if os.environ.get("MYVID_ISOLATED_TEST") != "1" or os.environ.get("QT_QPA_PLATFORM") != "wayland":
    os.environ.setdefault("MYVID_WESTON_SHELL", "desktop")
    launcher = str(ROOT / "tests/sandbox.sh")
    os.execv(launcher, [launcher, "wayland", sys.executable, *sys.argv])

with tempfile.TemporaryDirectory(dir=ROOT / ".tmp") as d:
    tmp = Path(d)
    clip = tmp / "clip.mp4"
    subprocess.run(["ffmpeg", "-hide_banner", "-loglevel", "error", "-y",
                    "-f", "lavfi", "-i", "testsrc2=size=1280x540:rate=60",
                    "-f", "lavfi", "-i", "sine=frequency=440",
                    "-t", "8", "-c:v", "libx264", "-preset", "ultrafast",
                    "-c:a", "aac", str(clip)], check=True)
    clip.with_suffix(".srt").write_text("1\n00:00:00,000 --> 00:00:07,000\nTest\n")
    env = dict(os.environ)
    env.update(MYVID_EFFECT_PROFILE="1", MYVID_UI_PROFILE="1",
               MYVID_TEST_POPUP=str(tmp / "popup.png"), MYVID_TEST_SUB_DIALOG=str(tmp / "subtitle.png"),
               MYVID_TEST_FRAME=str(tmp / "frame.png"), MYVID_TEST_FILE_PANEL=str(tmp / "file.png"))
    result = subprocess.run([env.get("MYVID_TEST_BIN", str(ROOT / "build/qa/myvid")),
                             "--self-test", str(clip)], env=env,
                            capture_output=True, text=True, timeout=30)
    print(result.stderr)
    assert result.returncode == 0, result.returncode
    screenshots = ("popup.png", "subtitle.png", "frame.png", "file.png")
    for name in screenshots:
        assert (tmp / name).stat().st_size > 0, name
    if os.environ.get("MYVID_TEST_KEEP"):
        import shutil
        for name in screenshots:
            shutil.copyfile(tmp / name, ROOT / ".tmp" / ("ui-" + name))
