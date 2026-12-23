#!/usr/bin/env python3
"""Compare synthetic static-source native first-paste screenshots.

Supply runtime directories from --capture baseline and candidate fixture
runs. No desktop capture, and no image packages beyond test-only FFmpeg.
"""
import argparse
import pathlib
import subprocess

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("baseline", type=pathlib.Path)
parser.add_argument("candidate", type=pathlib.Path)
args = parser.parse_args()


def load(directory, name, shape):
    path = directory / (name + ".png")
    dimensions = subprocess.check_output(
        ["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries",
         "stream=width,height", "-of", "csv=p=0", str(path)], text=True).strip()
    assert tuple(map(int, dimensions.split(","))) == shape, (path, dimensions, shape)
    result = subprocess.check_output(
        ["ffmpeg", "-nostdin", "-v", "error", "-threads", "1", "-i", str(path),
         "-f", "rawvideo", "-pix_fmt", "rgb24", "-threads", "1", "-"])
    assert len(result) == shape[0] * shape[1] * 3
    return result


def compare(a, b):
    assert len(a) == len(b)
    count = len(a) // 3
    exact = over5 = over20 = total = 0
    for i in range(0, len(a), 3):
        d = max(abs(a[i]-b[i]), abs(a[i+1]-b[i+1]), abs(a[i+2]-b[i+2]))
        total += d
        exact += d == 0
        over5 += d > 5
        over20 += d > 20
    return dict(exact=exact/count, over5=over5/count, over20=over20/count,
                mean_max_delta=total/count)


images = {}
for name, shape in (("idle", (1280, 800)), ("normal", (640, 800)), ("popup", (640, 800))):
    a, b = (load(path, name, shape) for path in (args.baseline, args.candidate))
    images[name] = (a, b)
    stats = compare(a, b)
    print(name, stats, flush=True)
    if name == "normal":
        # Static SMPTE video and hidden controls. Only final rounding/
        # dithering noise is expected.
        assert stats["over5"] <= .001 and stats["mean_max_delta"] <= .1, stats
    else:
        # Cursor/URL port, playback time and seek thumb can legitimately
        # differ. Widespread changes to frost tint or opaque areas cannot.
        assert stats["over20"] <= .03 and stats["mean_max_delta"] <= 2, stats

baseline_popup = compare(images["normal"][0], images["popup"][0])
candidate_popup = compare(images["normal"][1], images["popup"][1])
print("popup coverage baseline/candidate", baseline_popup["over20"], candidate_popup["over20"])
assert baseline_popup["over20"] > .1, "reference popup was not visible"
assert abs(baseline_popup["over20"] - candidate_popup["over20"]) <= .02
print("NATIVE FIRST PASTE PIXELS PASS")
