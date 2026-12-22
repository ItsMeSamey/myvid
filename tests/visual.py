#!/usr/bin/env python3
"""Isolated graphical smoke test, never opens a window on the active desktop."""
import os
from pathlib import Path
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
(ROOT / ".tmp").mkdir(exist_ok=True)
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
    env.pop("MYVID_HEADLESS_TEST", None)
    env.update(QT_QPA_PLATFORM="xcb", MYVID_QUIET_TEST="1",
               MYVID_TEST_NO_PREFS="1", MYVID_EFFECT_PROFILE="1",
               MYVID_UI_PROFILE="1", MYVID_TEST_POPUP=str(tmp / "popup.png"),
               MYVID_TEST_SUB_DIALOG=str(tmp / "subtitle.png"))
    with subprocess.Popen(["Xvfb", "-displayfd", "1", "-screen", "0",
                           "1280x800x24", "-nolisten", "tcp"],
                          stdout=subprocess.PIPE, text=True) as server:
        try:
            env["DISPLAY"] = ":" + server.stdout.readline().strip()
            result = subprocess.run([env.get("MYVID_TEST_BIN", str(ROOT / "build/myvid")),
                                     "--self-test", str(clip)], env=env,
                                    capture_output=True, text=True, timeout=30)
            print(result.stderr)
            assert result.returncode == 0, result.returncode
            assert (tmp / "popup.png").stat().st_size > 0
            assert (tmp / "subtitle.png").stat().st_size > 0
        finally:
            server.terminate()
