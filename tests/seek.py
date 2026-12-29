#!/usr/bin/env python3
"""Time real paused seeks on long-GOP video using the private Qt display."""

import argparse
import json
import math
import os
from pathlib import Path
import re
import resource
import statistics
import subprocess
import sys
import tempfile
import time

# Import the shared helper without leaving bytecode in the checkout.
sys.dont_write_bytecode = True
from performance import FORMATS, ROOT, SCRATCH, checksum, installed_player_active, isolated_environment, terminate
FORMATS = {**FORMATS, "hevc-8": ("hevc", "yuv420p", [])}

PREFIX = "MYVID_SEEK_JSON "


def fixture(folder, case, reuse):
    codec, pix, _ = FORMATS[case]
    path = folder / f"{case}.mp4" if reuse is None else reuse / f"{case}.mp4"
    if reuse is None:
        encoder = (["-c:v", "libx264", "-preset", "fast", "-x264-params",
                    "keyint=360:min-keyint=360:scenecut=0:open-gop=0"]
                   if codec == "h264" else
                   ["-c:v", "libx265", "-preset", "fast", "-x265-params",
                    "keyint=360:min-keyint=360:scenecut=0:open-gop=0:pools=2:frame-threads=2:log-level=error"])
        subprocess.run([
            "ffmpeg", "-hide_banner", "-loglevel", "error", "-n", "-filter_threads", "2",
            "-f", "lavfi", "-i", f"testsrc2=size=1920x1080:rate=60,format={pix}",
            "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000",
            "-map", "0:v:0", "-map", "1:a:0", "-t", "12", *encoder,
            "-threads", "2", "-pix_fmt", pix, "-c:a", "aac", "-movflags", "+faststart", str(path),
        ], check=True)
    path = path.resolve(strict=True)
    if not path.is_relative_to(reuse or folder):
        raise RuntimeError("Fixture escaped its private scratch cohort")
    probe = json.loads(subprocess.check_output([
        "ffprobe", "-v", "error", "-select_streams", "v:0", "-show_streams", "-show_packets",
        "-show_entries", "stream=codec_name,pix_fmt,width,height,avg_frame_rate:packet=pts_time,flags",
        "-of", "json", str(path)], text=True))
    video, packets = probe["streams"][0], probe["packets"]
    keyframes = sorted(float(p["pts_time"]) for p in packets if "K" in p["flags"])
    expected = (codec, pix, 1920, 1080, "60/1", 720, [0.0, 6.0])
    got = (*(video[k] for k in ("codec_name", "pix_fmt", "width", "height", "avg_frame_rate")),
           len(packets), keyframes)
    if got != expected:
        raise RuntimeError(f"Wrong long-GOP fixture: {got!r} != {expected!r}")
    return path, {"sha256": checksum(path), "keyframes": keyframes}


def remapped_surface_generations(lines):
    """Require a new wl_surface object, not only a new xdg role or numeric ID."""
    generation, role, verified = {}, None, 0
    after_seeks = False
    destroyed = False
    create = re.compile(r"-> wl_compositor#\d+\.create_surface\(new id wl_surface#(\d+)\)")
    assign = re.compile(r"-> xdg_wm_base#\d+\.get_xdg_surface\(new id xdg_surface#\d+, wl_surface#(\d+)\)")
    destroy = re.compile(r"-> wl_surface#(\d+)\.destroy\(\)")
    for index, line in enumerate(lines):
        if line.startswith(PREFIX):
            kind = json.loads(line[len(PREFIX):]).get("kind")
            if kind == "scrub":
                after_seeks = True
            elif kind == "complete":
                break
        if found := create.search(line):
            generation[found[1]] = index
        if found := destroy.search(line):
            if role == (found[1], generation.get(found[1])):
                destroyed = True
        if found := assign.search(line):
            assigned = found[1], generation.get(found[1])
            if after_seeks:
                if not destroyed or assigned[1] is None or assigned == role:
                    return -1
                verified += 1
            role = assigned
            destroyed = False
    return verified


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--binary", type=Path, default=ROOT / "build/qa/myvid")
    p.add_argument("--expect-sha256")
    p.add_argument("--backend", choices=["software", "cuda"], default="software")
    p.add_argument("--format", action="append", choices=FORMATS)
    p.add_argument("--fixtures-from", type=Path)
    p.add_argument("--fixtures-only", action="store_true")
    p.add_argument("--queue", type=int, choices=(1, 2), default=2,
                   help="Use the isolated A/B queue override only for limit 1.")
    p.add_argument("--compositor-minimize", action="store_true",
                   help="Require actual compositor minimize; default covers explicit hide/show.")
    p.add_argument("--require-fresh-wayland-surface", action="store_true",
                   help="Verify published Wayland protocol remaps and a retained paused still.")
    p.add_argument("--max-p95-ms", type=float, default=300.0)
    args = p.parse_args()
    if args.require_fresh_wayland_surface and args.compositor_minimize:
        p.error("fresh native surface is specific to explicit hide/show, not minimize")
    if args.max_p95_ms <= 0:
        p.error("--max-p95-ms must be positive")
    if args.fixtures_from:
        args.fixtures_from = args.fixtures_from.resolve(strict=True)
        if not args.fixtures_from.is_dir() or not args.fixtures_from.is_relative_to(SCRATCH.resolve()):
            p.error("--fixtures-from must stay inside .tmp")
    if not args.fixtures_only:
        if args.backend == "cuda" and installed_player_active():
            p.error("CUDA seek benchmark deferred while installed MyVid is running")
        env = isolated_environment()
        if args.queue == 1:
            env["MYVID_TEST_PRESENT_QUEUE"] = "1"
        env.pop("MYVID_PERF_TEST", None)
        env.pop("MYVID_HEADLESS_TEST", None)
        env.pop("MYVID_SEEK_COMPOSITOR_MINIMIZE", None)
        env.pop("MYVID_SEEK_VERIFY_PAUSED_STILL", None)
        env.update(MYVID_SEEK_TEST="1", MYVID_HWDEC=args.backend)
        if args.require_fresh_wayland_surface:
            env.update(WAYLAND_DEBUG="client", MYVID_SEEK_VERIFY_PAUSED_STILL="1")
        if args.compositor_minimize:
            env["MYVID_SEEK_COMPOSITOR_MINIMIZE"] = "1"
        binary = args.binary.resolve(strict=True)
        digest = checksum(binary)
        if args.expect_sha256 and digest != args.expect_sha256.lower():
            p.error("Binary does not match requested SHA-256")
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    SCRATCH.mkdir(exist_ok=True)
    folder = Path(tempfile.mkdtemp(prefix="seek-", dir=SCRATCH))
    print("Seek artifacts:", folder, flush=True)
    results = {"runs": {}}
    if not args.fixtures_only:
        results.update(binary=str(binary), sha256=digest, backend=args.backend, queue_requested=args.queue)
    failed = False
    for case in args.format or ("h264-8", "hevc-10"):
        path, proof = fixture(folder, case, args.fixtures_from)
        if args.fixtures_only:
            print(case, proof, flush=True)
            results["runs"][case] = proof
            continue
        if args.backend == "cuda" and installed_player_active():
            raise RuntimeError("Installed MyVid opened during CUDA matrix; further cases deferred")
        log = folder / f"{case}.log"
        with log.open("wb") as out:
            proc = subprocess.Popen([str(binary), "--self-test", str(path)], env=env,
                                    stdout=out, stderr=subprocess.STDOUT)
            try:
                deadline = time.monotonic() + 45
                while (status := proc.poll()) is None:
                    if args.backend == "cuda" and installed_player_active():
                        status = "installed player opened"
                        break
                    if time.monotonic() >= deadline:
                        status = "timeout"
                        break
                    time.sleep(.5)
            finally:
                terminate(proc)
        lines = log.read_text(errors="replace").splitlines()
        records = [json.loads(line[len(PREFIX):]) for line in lines if line.startswith(PREFIX)]
        seeks = [r for r in records if r["kind"] in {"paused", "scrub"}]
        latency = sorted(r["ms"] for r in seeks)
        issues = []
        completion = {"kind": "complete", "lifecycle": "minimize" if args.compositor_minimize else "hide-show"}
        if status != 0 or not records or records[-1] != completion:
            issues.append("missing successful production completion")
        if args.require_fresh_wayland_surface:
            if remapped_surface_generations(lines) != 2:
                issues.append("playing and paused hide/show did not each allocate a fresh wl_surface")
            paused_stills = [record for record in records if record["kind"] == "paused-still"]
            if (len(paused_stills) != 1 or not paused_stills[0].get("context-preserved")
                    or paused_stills[0].get("colored", 0) < 20
                    or paused_stills[0].get("changed", 999) > 1):
                issues.append("real previously paused pixels or GL context did not survive remapping")
        if len(seeks) != 6 or sum(r["kind"] == "scrub" for r in seeks) != 1:
            issues.append("missing five paused seeks and one coalesced scrub")
        for r in seeks:
            if (r["epoch"] <= r["previous_epoch"] or not 0 <= r["ms"] <= 10000
                    or abs(r["pts"] - r["target"]) > 1.0 / 60 + 0.002
                    or r["backend"] != args.backend):
                issues.append(f"incorrect displayed seek result: {r}")
        p95 = latency[math.ceil(len(latency) * .95) - 1] if latency else None
        if p95 is None or p95 > args.max_p95_ms:
            issues.append(f"p95 exceeds {args.max_p95_ms:g} ms")
        if checksum(binary) != digest:
            issues.append("production binary changed during test")
        result = dict(proof, status=status, records=records, issues=issues,
                      p50_ms=statistics.median(latency) if latency else None, p95_ms=p95)
        results["runs"][case] = result
        print(json.dumps({case: result}), flush=True)
        failed |= bool(issues)
    (folder / "results.json").write_text(json.dumps(results, indent=2) + "\n")
    return int(failed)


if __name__ == "__main__":
    raise SystemExit(main())
