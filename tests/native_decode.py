"""Verify the independent FFmpeg decoder, optionally with NVIDIA hardware."""
import os
import subprocess
import tempfile
from pathlib import Path

root = Path(__file__).resolve().parents[1]
(root / ".tmp").mkdir(exist_ok=True)
with tempfile.TemporaryDirectory(dir=root / ".tmp") as directory:
    clip = Path(directory) / "clip.mp4"
    subprocess.run(["ffmpeg", "-v", "error", "-y", "-f", "lavfi", "-i",
                    "testsrc2=size=640x360:rate=30", "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000", "-t", "2", "-c:a", "aac", "-c:v", "libx264", str(clip)], check=True)
    env = {key: value for key, value in os.environ.items() if key != "MYVID_NATIVE_AUDIO_SINK"}
    binary = root / "target/release/myvid-decode"
    for hardware in (False, True) if os.getenv("MYVID_TEST_CUDA") == "1" else (False,):
        result = subprocess.check_output([str(binary), str(clip)] + (["--cuda"] if hardware else ["--software"]), text=True, env=env)
        print(result.strip())
        assert "audio_samples=96000 audio_rate=48000 pcm_bytes=768000" in result
        assert "frames=60 " in result and f"gpu_frames={60 if hardware else 0} " in result
        assert "first_pts=Some(0)" in result and "last_pts=Some(30208)" in result
    auto = subprocess.check_output([str(binary), str(clip)], text=True, env=env)
    print(auto.strip())
    assert "frames=60 " in auto
    if os.getenv("MYVID_TEST_CUDA") == "1":
        assert "backend=cuda" in auto and "gpu_frames=60 cuda_planes=60 " in auto
    if os.getenv("MYVID_TEST_CUDA_GL") == "1":
        assert "gl_frames=60 " in auto
    assert "libmpv" not in subprocess.check_output(["ldd", str(binary)], text=True)
