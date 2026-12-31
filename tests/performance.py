#!/usr/bin/env python3
"""Measure the production Qt/FFmpeg path to EOF in private Wayland and audio sessions.

The historical zero_copy_presented key is retired: it counted hardware-source
draws, not zero-copy or even completed swaps. presented retains its historical
unique-paint meaning; actual_swaps is the accepted unique Qt swap count. No
counter here attests to Wayland direct scanout or physical display.
"""
import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import re
import resource
import shutil
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
SCRATCH = ROOT / ".tmp"
PREFIX = "MYVID_PERF_JSON "
FORMATS = {
    "h264-8": ("h264", "yuv420p", ["-c:v", "libx264", "-preset", "fast", "-crf", "19"]),
    "hevc-10": ("hevc", "yuv420p10le", ["-c:v", "libx265", "-preset", "fast", "-crf", "21",
                                       "-x265-params", "pools=2:frame-threads=2:log-level=error"]),
}
CLOCK_TICKS = os.sysconf("SC_CLK_TCK")


def upload_route_issues(metrics, backend, minimum_swaps):
    """Validate decoder-to-GL route at accepted Qt swaps, not compositor scanout."""
    graphics = metrics.get("graphics")
    if not isinstance(graphics, dict):
        return ["missing graphics route counters"]
    fields = ("cpu_upload_swaps", "cuda_copy_swaps", "vaapi_dmabuf_swaps")
    routes = [graphics.get(name) for name in fields]
    if any(type(n) is not int or n < 0 for n in routes):
        return ["missing or malformed decoder-to-GL route counts"]
    cpu, cuda, vaapi = routes
    swaps = metrics.get("actual_swaps")
    hardware_paints = metrics.get("hardware_surface_paints")
    paints = metrics.get("presented")
    gpu_decoded = metrics.get("gpu_decoded")
    observed_backend = metrics.get("backend")
    if (any(type(n) is not int or n < 0 for n in (swaps, hardware_paints, paints, gpu_decoded))
            or not isinstance(observed_backend, str)
            or sum(routes) != swaps or swaps > paints or hardware_paints > paints
            or cuda + vaapi > hardware_paints or cpu > paints - hardware_paints):
        return ["decoder-to-GL routes do not reconcile with accepted Qt swaps"]
    issues = []
    if swaps < minimum_swaps:
        issues.append(f"accepted Qt swaps {swaps}, below required {minimum_swaps:.2f}")
    if backend == "cuda" and (observed_backend != "cuda" or gpu_decoded < swaps
                              or not cuda or cuda != swaps):
        issues.append("CUDA requested but not every accepted swap used a decoded CUDA copy")
    # Explicit VAAPI benchmarks measure DMA-BUF presentation. A successful
    # VAAPI decoder alone also permits a CPU transfer fallback in the player.
    if backend == "vaapi" and (observed_backend != "vaapi" or gpu_decoded < swaps
                               or not vaapi or vaapi != swaps):
        issues.append("VAAPI requested but not every accepted swap used a decoded DMA-BUF surface")
    if backend == "software" and (metrics["gpu_decoded"] or hardware_paints or cuda or vaapi):
        issues.append("software requested but a hardware decoder surface route was observed")
    return issues


def buffer_issues(metrics, backend, queue, width, height, depth):
    """Check all successful uploads, including frames superseded before swap."""
    issues = []
    limit = metrics.get("video-present-queue-limit")
    if type(limit) is not int or limit != (queue or 2):
        issues.append(f"queue receipt {limit} does not match expected {queue or 2}")
    g = metrics.get("graphics")
    keys = ("uploaded", "cpu_uploads", "cpu_visible_bytes", "cpu_plane_uploads", "cuda_copies", "vaapi_imports", "cuda_visible_bytes",
            "plane_sets_created", "peak_plane_nominal_bytes", "peak_draw_effect_nominal_bytes",
            "total_effect_bytes", "cpu_upload_swaps", "cuda_copy_swaps", "vaapi_dmabuf_swaps")
    if not isinstance(g, dict) or any(type(g.get(k)) is not int or g[k] < 0 for k in keys):
        return issues + ["missing or malformed upload and buffer counters"]
    uploads = (g["cpu_uploads"], g["cuda_copies"], g["vaapi_imports"])
    swaps = (g["cpu_upload_swaps"], g["cuda_copy_swaps"], g["vaapi_dmabuf_swaps"])
    if not g["uploaded"] or sum(uploads) != g["uploaded"] or any(s > u for s, u in zip(swaps, uploads)):
        issues.append("successful uploads do not reconcile with swap routes")
    routes = {"software": 0, "cuda": 1, "vaapi": 2}
    if backend in routes and uploads[routes[backend]] != g["uploaded"]:
        issues.append(f"unexpected fallback or mixed uploads for {backend}")
    if not g["plane_sets_created"] or not g["total_effect_bytes"] <= g["peak_draw_effect_nominal_bytes"] <= 72000:
        issues.append("invalid plane allocation or draw effect budget")
    # Synthetic fixtures have one unchanged NV12 or P010 native raster.
    size = (width * height + 2 * ((width + 1) // 2) * ((height + 1) // 2)) * (2 if depth == 10 else 1)
    if g["cuda_visible_bytes"] != size * g["cuda_copies"]:
        issues.append("CUDA visible copy bytes disagree with native raster")
    # The fixed H.264 and HEVC software fixtures decode to planar Y/U/V.
    # Reject silent RGBA conversion or extra plane allocation on a stable clip.
    if not g["cpu_uploads"] and (g["cpu_visible_bytes"] or g["cpu_plane_uploads"]):
        issues.append("CPU transfer counters without CPU uploads")
    if backend == "software" and (g["cpu_visible_bytes"] != size * g["cpu_uploads"]
                                  or g["cpu_plane_uploads"] != 3 * g["cpu_uploads"]):
        issues.append("CPU upload bytes or plane count disagree with planar fixture")
    if backend in ("software", "cuda"):
        if g["plane_sets_created"] != 1 or g["peak_plane_nominal_bytes"] != size:
            issues.append("expected one reusable native plane set for the fixed raster")
    return issues


def args_for_run():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--binary", type=Path, default=Path(os.environ.get("MYVID_TEST_BIN", ROOT / "build/qa/myvid")))
    p.add_argument("--backend", action="append", choices=["auto", "cuda", "vaapi", "software"],
                   help="Repeat for comparison. VAAPI requires DMA-BUF imports and MYVID_VAAPI_RENDER_NODE.")
    p.add_argument("--format", action="append", choices=FORMATS, help="Repeat for selection. Default: both.")
    p.add_argument("--size", default="1920x1080")
    p.add_argument("--fps", type=int, default=60, choices=[24, 25, 30, 50, 60])
    p.add_argument("--seconds", type=int, default=8, choices=range(4, 31), metavar="4..30")
    p.add_argument("--repeat", type=int, default=1, choices=range(1, 6))
    p.add_argument("--expect-sha256", help="Refuse to run a different binary.")
    p.add_argument("--fixtures-from", type=Path, help="Reuse matching synthetic inputs from a prior .tmp benchmark.")
    p.add_argument("--min-presented-ratio", type=float, default=0.95,
                   help="Fail if fewer than this fraction of input frames reach a unique accepted Qt swap. Default: 0.95.")
    p.add_argument("--require-vram", action="store_true", help="Require positive per-PID NVIDIA samples on CUDA.")
    p.add_argument("--queue", action="append", type=int, choices=(1, 2),
                   help="Request a private test queue limit; repeat 2 and 1 for paired A/B.")
    p.add_argument("--fixtures-only", action="store_true", help="Only prepare synthetic media; no player/compositor/GPU.")
    p.add_argument("--memory-profile", action="store_true", help="Report decoded hardware surface/pool diagnostics and sampled working memory.")
    args = p.parse_args()
    match = re.fullmatch(r"([1-9][0-9]{1,3})x([1-9][0-9]{1,3})", args.size)
    if not match:
        p.error("--size must be WIDTHxHEIGHT")
    args.width, args.height = map(int, match.groups())
    if args.width % 2 or args.height % 2 or not (64 <= args.width <= 3840 and 64 <= args.height <= 2160):
        p.error("--size must have even dimensions between 64x64 and 3840x2160")
    if not 0 < args.min_presented_ratio <= 1:
        p.error("--min-presented-ratio must be greater than zero and at most one")
    if args.fixtures_from is not None:
        args.fixtures_from = args.fixtures_from.resolve(strict=True)
        if not args.fixtures_from.is_dir() or not args.fixtures_from.is_relative_to(SCRATCH.resolve()):
            p.error("--fixtures-from must stay within the workspace .tmp directory")
    if not args.fixtures_only and "vaapi" in (args.backend or []):
        node = os.environ.get("MYVID_VAAPI_RENDER_NODE", "")
        match = re.fullmatch(r"/dev/dri/renderD([0-9]{3})", node)
        if not match or not 128 <= int(match[1]) <= 255 or not Path(node).is_char_device():
            p.error("VAAPI import requires MYVID_VAAPI_RENDER_NODE set to an available /dev/dri/renderD128..255")
    return args


def isolated_environment():
    # The launcher clears the real display/audio routes, creates a private
    # compositor and verifies that its sole audio sink is muted and <=5%.
    if os.environ.get("MYVID_ISOLATED_TEST") != "1" or os.environ.get("QT_QPA_PLATFORM") != "wayland":
        launcher = str(ROOT / "tests/sandbox.sh")
        os.execv(launcher, [launcher, "wayland", sys.executable, *sys.argv])
    runtime = Path(os.environ.get("XDG_RUNTIME_DIR", "/invalid"))
    server = f"unix:{runtime}/pulse/native"
    if (os.environ.get("WAYLAND_DISPLAY") != "myvid-isolated"
            or not (runtime / "myvid-isolated").is_socket()
            or os.environ.get("PULSE_SERVER") != server
            or os.environ.get("PULSE_SINK") != "myvid_null"):
        raise RuntimeError("Playback benchmarking requires the private Weston/Pulse sandbox")
    pulse = ["pactl", "-s", server]
    def output(*pactl_args):
        return subprocess.check_output([*pulse, *pactl_args], text=True, env={**os.environ, "LC_ALL": "C"})
    names = [line.split()[1] for line in output("list", "short", "sinks").splitlines() if line.strip()]
    volumes = re.findall(r"(\d+)%", output("get-sink-volume", "myvid_null"))
    if (names != ["myvid_null"] or not volumes or any(int(v) > 5 for v in volumes)
            or output("get-sink-mute", "myvid_null").strip() != "Mute: yes"):
        raise RuntimeError("Benchmark refused: private audio sink is not positively verified as muted at <=5%")
    return {k: v for k, v in os.environ.items() if not k.startswith("MYVID_TEST_")}


def checksum(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def fixture(folder, case, args):
    codec, pix_fmt, encoder = FORMATS[case]
    source = getattr(args, "fixtures_from", None)
    path = (source or folder) / f"{case}.mp4"
    if source:
        path = path.resolve(strict=True)
        if not path.is_relative_to(source) or not path.is_file():
            raise RuntimeError("Invalid pre-generated benchmark fixture")
    else:
        subprocess.run([
            "ffmpeg", "-hide_banner", "-loglevel", "error", "-n", "-filter_threads", "2",
            "-f", "lavfi", "-i", f"testsrc2=size={args.size}:rate={args.fps},format={pix_fmt}",
            "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000",
            "-map", "0:v:0", "-map", "1:a:0", "-t", str(args.seconds),
            *encoder, "-threads", "2", "-pix_fmt", pix_fmt, "-c:a", "aac", "-ar", "48000",
            "-movflags", "+faststart", str(path),
        ], check=True)
    probe = json.loads(subprocess.check_output([
        "ffprobe", "-v", "error", "-select_streams", "v:0", "-count_packets",
        "-show_entries", "stream=codec_name,pix_fmt,width,height,avg_frame_rate,nb_read_packets",
        "-of", "json", str(path),
    ], text=True))["streams"][0]
    expected = (codec, pix_fmt, args.width, args.height, f"{args.fps}/1", args.fps * args.seconds)
    observed = (probe["codec_name"], probe["pix_fmt"], probe["width"], probe["height"],
                probe["avg_frame_rate"], int(probe["nb_read_packets"]))
    if observed != expected:
        raise RuntimeError(f"Incorrect synthetic fixture: {observed!r} != {expected!r}")
    media = {**probe, "sha256": checksum(path), "bytes": path.stat().st_size}
    if source:
        manifest = source / "fixtures.json"
        if manifest.is_file():
            previous = json.loads(manifest.read_text())
        else:
            previous = json.loads((source / "results.json").read_text())["fixtures"]
        if media != previous.get(case):
            raise RuntimeError(f"Benchmark fixture changed since generation: {case}")
    return path, media


def process_sample(pid):
    base = Path(f"/proc/{pid}")
    try:
        tail = (base / "stat").read_text().rsplit(")", 1)[1].split()
        rss = dict(re.findall(r"^(VmRSS|VmHWM|VmSwap):\s+(\d+) kB$", (base / "status").read_text(), re.M))
        # The tail starts at state (field 3); utime/stime are fields 14/15.
        return int(tail[11]) + int(tail[12]), int(rss.get("VmRSS", 0)), int(rss.get("VmHWM", 0)), int(rss.get("VmSwap", 0))
    except (FileNotFoundError, ProcessLookupError, PermissionError, IndexError, ValueError):
        return None


def gpu_samples(path, pid):
    if not path.exists():
        return {}
    samples = {}
    for line in path.read_text(errors="replace").splitlines():
        p = line.split()
        if len(p) >= 4 and p[0].isdigit() and p[1] == str(pid) and p[3].isdigit():
            samples.setdefault(p[0], []).append(int(p[3]))
    # A graphics and a compute row can represent the same PID/context.
    # Report per-card peaks, never sum duplicated rows or use global deltas.
    return {device: {"peak_fb_mib": max(values), "samples": len(values)}
            for device, values in samples.items()}


def terminate(process):
    if process is None:
        return
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=3)
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait()


def installed_player_active():
    # Explicitly avoid competing with a running installed player's real GPU
    # work. An executable replaced by pacman still counts until it exits.
    for proc in Path("/proc").iterdir():
        if not proc.name.isdigit():
            continue
        try:
            if os.readlink(proc / "exe").removesuffix(" (deleted)") == "/usr/bin/myvid":
                return True
        except (OSError, PermissionError):
            pass
    return False


def one_run(binary, clip, backend, args, env, logstem, queue, case):
    if installed_player_active():
        raise RuntimeError("Benchmark deferred while installed MyVid is running")
    out = logstem.with_suffix(".log")
    gpu = logstem.with_suffix(".nvidia-pmon")
    gpu_log = logstem.with_suffix(".nvidia-error")
    monitor = None
    start = time.monotonic()
    best_ticks = best_rss = best_hwm = best_swap = proc_samples = 0
    with out.open("wb") as logs, gpu_log.open("wb") as gpu_errors:
        if shutil.which("nvidia-smi"):
            monitor = subprocess.Popen(["nvidia-smi", "pmon", "-s", "m", "-d", "1",
                                        "-c", str(args.seconds + 22), "-f", str(gpu)],
                                       stdout=subprocess.DEVNULL, stderr=gpu_errors)
        run = None
        try:
            start = time.monotonic()
            run = subprocess.Popen([str(binary), "--self-test", str(clip)],
                                   env={**env, "MYVID_PERF_TEST": "1", "MYVID_HWDEC": backend,
                                        "MYVID_TEST_NO_PREFS": "1", "MYVID_QUIET_TEST": "1",
                                        **({"MYVID_VAAPI_DMABUF": "1"} if backend == "vaapi" else {}),
                                        **({"MYVID_HW_MEMORY_PROFILE": "1"} if args.memory_profile else {}),
                                        **({"MYVID_TEST_PRESENT_QUEUE": "1"} if queue == 1 else {})},
                                   stdout=logs, stderr=subprocess.STDOUT)
            deadline = start + args.seconds + 18
            next_activity_check = start + .5
            while True:
                if (sample := process_sample(run.pid)) is not None:
                    ticks, rss, hwm, swap = sample
                    best_ticks = max(best_ticks, ticks)
                    best_rss = max(best_rss, rss)
                    best_hwm = max(best_hwm, hwm)
                    best_swap = max(best_swap, swap)
                    proc_samples += 1
                if (status := run.poll()) is not None:
                    break
                now = time.monotonic()
                if now >= next_activity_check:
                    if installed_player_active():
                        raise RuntimeError("Stopped benchmark because installed MyVid opened")
                    next_activity_check = now + .5
                if now >= deadline:
                    raise RuntimeError(f"Timed out in production self-test: {out}")
                time.sleep(.05)
            elapsed = time.monotonic() - start
        finally:
            terminate(run)
            terminate(monitor)
    text = out.read_text(errors="replace")
    markers = [line.removeprefix(PREFIX) for line in text.splitlines() if line.startswith(PREFIX)]
    if len(markers) != 1:
        raise RuntimeError(f"Production benchmark failed (exit {status}; {len(markers)} metrics records): {out}")
    metrics = json.loads(markers[0])
    required = {"first_paint_ms", "load_to_first_paint_ms", "elapsed_ms", "decoded", "presented",
                "dropped", "gpu_decoded", "hardware_surface_paints", "actual_swaps", "graphics", "audio", "backend", "eof", "width", "height"}
    if missing := required - metrics.keys():
        raise RuntimeError(f"Missing production counters {sorted(missing)}: {out}")
    counts = [metrics[k] for k in ("decoded", "presented", "dropped", "gpu_decoded", "hardware_surface_paints", "actual_swaps", "audio")]
    expected_frames = args.fps * args.seconds
    issues = []
    if status != 0:
        issues.append(f"production executable failed during or after playback (exit {status})")
    if metrics["decoded"] != expected_frames:
        issues.append(f"reported decoded={metrics['decoded']} != fixture frames={expected_frames}")
    if (any(type(n) is not int or n < 0 for n in counts)
            or not 0 < metrics["presented"] <= metrics["decoded"]
            or metrics["dropped"] > metrics["decoded"] or metrics["gpu_decoded"] > metrics["decoded"]
            or metrics["hardware_surface_paints"] > metrics["presented"] or metrics["actual_swaps"] > metrics["presented"] or not metrics["audio"]
            or metrics["eof"] is not True or (metrics["width"], metrics["height"]) != (args.width, args.height)):
        issues.append("incorrect or incomplete playback counters")
    times = [metrics[k] for k in ("load_to_first_paint_ms", "first_paint_ms", "elapsed_ms")]
    if any(type(t) not in (float, int) or not math.isfinite(t) or t <= 0 for t in times) or times != sorted(times):
        issues.append("invalid first-frame timings")
    issues.extend(upload_route_issues(metrics, backend, expected_frames * args.min_presented_ratio))
    vram = gpu_samples(gpu, run.pid)
    if args.require_vram and backend == "cuda" and not any(m["peak_fb_mib"] for m in vram.values()):
        issues.append("no positive per-PID NVIDIA framebuffer sample")
    queue_report = metrics.get("video-present-queue-limit")
    depth = 8 if case == "h264-8" else 10
    issues.extend(buffer_issues(metrics, backend, queue, args.width, args.height, depth))
    memory = [line.removeprefix("Hardware memory: ") for line in text.splitlines()
              if line.startswith("Hardware memory: ")] if args.memory_profile else None
    if backend == "vaapi" and "MYVID_DMABUF exact_vaapi_render_node=true" not in text.splitlines():
        issues.append("missing EGL and VAAPI render node match")
    if args.memory_profile and backend in ("cuda", "vaapi") and not memory:
        issues.append("missing production hardware memory diagnostics")
    texture_pattern = re.compile(r"^MYVID_MEMORY video_texture_nominal=(\d+) width=(\d+) height=(\d+)"
                                 r" layout=(\d+) bit_depth=(\d+) cpu_upload=(\d+)$", re.M)
    texture_rows = [dict(zip(("nominal_bytes", "width", "height", "layout", "bit_depth", "cpu_upload"),
                             map(int, m.groups()))) for m in texture_pattern.finditer(text)]
    if args.memory_profile and backend == "cuda":
        graphics = metrics["graphics"]
        if (not isinstance(graphics, dict) or not texture_rows
                or len(texture_rows) != graphics.get("plane_sets_created")
                or any((r["width"], r["height"], r["layout"], r["bit_depth"], r["cpu_upload"],
                                    r["nominal_bytes"]) != (args.width, args.height, 1, depth, 0,
                                    graphics.get("peak_plane_nominal_bytes")) for r in texture_rows)):
            issues.append("expected native CUDA texture allocation receipts")
    return {
        **metrics, "queue_requested": queue, "queue_receipt": queue_report,
        "video_plane_allocations": texture_rows, "requested_backend": backend, "expected_input_frames": expected_frames,
        "issues": issues, "exit_status": status, "effective_media_paints_per_second": round(metrics["presented"] / args.seconds, 2),
        "pid": run.pid, "wall_s": round(elapsed, 3),
        "process_cpu_s_sampled": round(best_ticks / CLOCK_TICKS, 3) if proc_samples else None,
        "process_cpu_pct_sampled": round(100 * best_ticks / CLOCK_TICKS / elapsed, 2) if proc_samples else None,
        "rss_peak_kib_sampled": best_rss if proc_samples else None,
        "rss_high_water_kib_sampled": best_hwm if proc_samples else None,
        "swap_peak_kib_sampled": best_swap if proc_samples else None, "proc_samples": proc_samples,
        "hardware_memory": memory,
        "nvidia_process_fb_mib": vram or None, "decoded_without_unique_paint": metrics["decoded"] - metrics["presented"],
        "decoded_without_accepted_qt_swap": metrics["decoded"] - metrics["actual_swaps"],
        "log": out.name,
    }


def main():
    args = args_for_run()
    if args.fixtures_only:
        SCRATCH.mkdir(exist_ok=True)
        folder = Path(tempfile.mkdtemp(prefix="perf-fixtures-", dir=SCRATCH))
        print(f"Native benchmark fixture directory: {folder}", flush=True)
        media = {case: fixture(folder, case, args)[1] for case in args.format or FORMATS}
        (folder / "fixtures.json").write_text(json.dumps(media, indent=2) + "\n")
        print(json.dumps(media), flush=True)
        return 0
    if installed_player_active():
        raise RuntimeError("Benchmark deferred while installed MyVid is running")
    env = isolated_environment()
    for key in ("MYVID_HW_MEMORY_PROFILE", "MYVID_TEST_PRESENT_QUEUE"):
        env.pop(key, None)
    # Keep crash evidence in stderr, not system-wide core dumps.
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    binary = args.binary.resolve(strict=True)
    binary_sha = checksum(binary)
    if args.expect_sha256 and binary_sha != args.expect_sha256.lower():
        raise RuntimeError("Refusing to run a different production binary")
    links = subprocess.check_output(["ldd", str(binary)], text=True)
    if "libmpv" in links.lower() or "not found" in links.lower():
        raise RuntimeError(f"Non-native or incomplete linkage:\n{links}")
    if "libavcodec" not in links or "libQt6" not in links:
        raise RuntimeError("Expected the production Qt and FFmpeg executable, not a decoder diagnostic")
    SCRATCH.mkdir(exist_ok=True)
    folder = Path(tempfile.mkdtemp(prefix="perf-", dir=SCRATCH))
    print(f"Native benchmark artifacts: {folder}", flush=True)
    git_head = subprocess.check_output(["git", "-C", str(ROOT), "rev-parse", "HEAD"], text=True).strip()
    results = {"binary": str(binary), "binary_sha256": binary_sha, "git_head": git_head,
               "fps": args.fps, "seconds": args.seconds, "source_size": args.size,
               "min_presented_ratio": args.min_presented_ratio,
               "fixture_source": str(args.fixtures_from or folder),
               "isolation": "Weston headless GL, private muted Pulse sink, 5% application volume",
               "startup_timing": "C++ main entry and open request to first unique Qt paint submission",
               "fixtures": {}, "runs": [], "errors": []}
    report = folder / "results.json"
    try:
        for case in args.format or FORMATS:
            clip, metadata = fixture(folder, case, args)
            results["fixtures"][case] = metadata
            for backend in args.backend or ["auto"]:
                for attempt in range(1, args.repeat + 1):
                    queues = list(dict.fromkeys(args.queue or [None]))
                    if attempt % 2 == 0:
                        queues.reverse()
                    for queue in queues:
                        logstem = folder / f"{case}-{backend}-q{queue or 'default'}-{attempt}"
                        try:
                            metrics = one_run(binary, clip, backend, args, env, logstem, queue, case)
                        except (RuntimeError, subprocess.SubprocessError) as error:
                            failure = {"fixture": case, "backend": backend, "attempt": attempt, "queue_requested": queue, "error": str(error)}
                            results["errors"].append(failure)
                            print(json.dumps(failure, sort_keys=True), file=sys.stderr, flush=True)
                            continue
                        if checksum(clip) != metadata["sha256"]:
                            raise RuntimeError("Synthetic fixture changed during benchmark")
                        if checksum(binary) != binary_sha:
                            raise RuntimeError("Production binary was replaced during benchmark")
                        result = {"fixture": case, "attempt": attempt, **metrics}
                        results["runs"].append(result)
                        print(json.dumps(result, sort_keys=True), flush=True)
    finally:
        report.write_text(json.dumps(results, indent=2, sort_keys=True) + "\n")
    print(f"Complete: {report}", flush=True)
    return int(bool(results["errors"] or any(run["issues"] for run in results["runs"])))


if __name__ == "__main__":
    sys.exit(main())
